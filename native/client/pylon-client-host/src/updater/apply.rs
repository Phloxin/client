//! Supervisor-side pending update persistence, verification, and platform installer execution.

use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

use serde::{Deserialize, Serialize};

use crate::{crash::wall_now_ms, instance::InstanceLock};

use super::{
    MAX_INSTALLER_BYTES, UpdateError,
    download::{
        open_private_file, remove_stale_regular_file, updates_dir, verify_file_sha256_and_size,
    },
};

/// File name inside `<data_dir>` handing off a verified downloaded update from worker to
/// supervisor.
pub const PENDING_UPDATE_FILE: &str = "pending-update.json";

/// Relaunch target after a `.deb` package update succeeds.
pub const DEB_RELAUNCH_BIN: &str = "/usr/bin/pylon";

/// Banner shown when a Windows "Restart & Install" setup process returns without terminating the
/// supervisor (including exit code 0 when UAC is cancelled on a silent all-users update).
pub const WINDOWS_UPDATE_CANCELLED_BANNER: &str =
    "The update was cancelled or could not be installed.";

/// Target installation kind recorded in `pending-update.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingInstallKind {
    WindowsPerUser,
    WindowsPerMachine,
    AppImage { target_path: PathBuf },
    Deb,
}

/// Update handoff record written atomically by the worker before exiting with
/// `APPLY_UPDATE_EXIT_CODE` (76) and consumed immediately by the supervisor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingUpdate {
    pub version: String,
    pub installer_path: PathBuf,
    pub expected_sha256: String,
    pub expected_size: u64,
    pub install_kind: PendingInstallKind,
    pub restart: bool,
}

/// Outcome returned by [`apply_pending_update`] telling the supervisor what to do next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// No `pending-update.json` was present.
    NoPendingUpdate,
    /// Update applied (or Windows install-on-quit spawned) with `restart == false`: supervisor
    /// should exit 0.
    DoneNoRestart,
    /// Linux update applied with `restart == true`: supervisor should drop `InstanceLock` and
    /// `exec` `program` with clean arguments.
    ExecRestart { program: PathBuf },
    /// Update failed or was cancelled while `restart == true`: supervisor keeps `InstanceLock` and
    /// relaunches the old worker with `--banner`.
    RelaunchOldWithBanner { message: String },
}

/// Outcome of the Windows setup invocation helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowsApplyOutcome {
    /// Setup launched for install-on-quit (`restart == false`); supervisor exits immediately.
    LaunchedNoRestart,
    /// Setup returned during "Restart & Install" (or failed to spawn), meaning Pylon was NOT
    /// replaced and the old worker must be relaunched with a banner.
    DidNotReplace(String),
}

/// Atomically writes `<data_dir>/pending-update.json` with `0o600` permissions on Unix.
pub fn write_pending_update(data_dir: &Path, pending: &PendingUpdate) -> io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let bytes = serde_json::to_vec_pretty(pending).map_err(io::Error::other)?;
    let target = data_dir.join(PENDING_UPDATE_FILE);
    let tmp = data_dir.join(format!("{PENDING_UPDATE_FILE}.{}.tmp", std::process::id()));
    remove_stale_regular_file(&tmp)?;
    let mut file = open_private_file(&tmp)?;
    file.write_all(&bytes)?;
    file.flush()?;
    file.sync_all()?;
    drop(file);
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Reads `<data_dir>/pending-update.json` and IMMEDIATELY deletes it before returning so stale
/// state can never survive into a relaunch or fallback restart.
pub fn consume_pending_update(data_dir: &Path) -> Result<Option<PendingUpdate>, UpdateError> {
    let path = data_dir.join(PENDING_UPDATE_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => {
            let _ = fs::remove_file(&path);
            bytes
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            let _ = fs::remove_file(&path);
            return Err(UpdateError::Io(err));
        }
    };
    let pending: PendingUpdate = serde_json::from_slice(&bytes).map_err(|err| {
        UpdateError::InvalidManifest(format!("corrupt pending-update.json: {err}"))
    })?;
    Ok(Some(pending))
}

/// Re-verifies that `pending.installer_path` canonicalizes inside `<data_dir>/updates/`, matches
/// install-kind path constraints, and matches `expected_size` and `expected_sha256` on disk.
pub fn verify_pending_installer(
    data_dir: &Path,
    pending: &PendingUpdate,
) -> Result<PathBuf, UpdateError> {
    let updates_root = updates_dir(data_dir);
    let canon_updates = fs::canonicalize(&updates_root).map_err(|err| {
        UpdateError::UnsafePath(format!(
            "updates directory {} is unavailable: {err}",
            updates_root.display()
        ))
    })?;
    let symlink_meta = fs::symlink_metadata(&pending.installer_path).map_err(|err| {
        UpdateError::UnsafePath(format!(
            "installer {} is unavailable: {err}",
            pending.installer_path.display()
        ))
    })?;
    if !symlink_meta.file_type().is_file() {
        return Err(UpdateError::UnsafePath(
            "installer path must be a regular file and not a symlink".into(),
        ));
    }
    let canon_installer = fs::canonicalize(&pending.installer_path).map_err(|err| {
        UpdateError::UnsafePath(format!(
            "installer {} is unavailable: {err}",
            pending.installer_path.display()
        ))
    })?;
    if !canon_installer.starts_with(&canon_updates) {
        return Err(UpdateError::UnsafePath(format!(
            "installer path {} lies outside {}",
            canon_installer.display(),
            canon_updates.display()
        )));
    }
    if !canon_installer.is_file() {
        return Err(UpdateError::UnsafePath(
            "installer path is not a regular file".into(),
        ));
    }
    if pending.expected_size == 0 || pending.expected_size > MAX_INSTALLER_BYTES {
        return Err(UpdateError::InvalidManifest(format!(
            "invalid pending installer size {}",
            pending.expected_size
        )));
    }
    verify_file_sha256_and_size(
        &canon_installer,
        &pending.expected_sha256,
        pending.expected_size,
    )?;

    match &pending.install_kind {
        PendingInstallKind::Deb => {
            let _ = deb_pkexec_args(&canon_installer)?;
        }
        PendingInstallKind::AppImage { target_path } => {
            if !target_path.is_absolute()
                || target_path.parent().is_none()
                || target_path.file_name().is_none()
                || target_path.to_string_lossy().contains('\0')
            {
                return Err(UpdateError::UnsafePath(
                    "AppImage target path must be a valid absolute file path".into(),
                ));
            }
        }
        PendingInstallKind::WindowsPerUser | PendingInstallKind::WindowsPerMachine => {}
    }

    Ok(canon_installer)
}

/// Replaces `target_path` with `installer_path` by writing a temporary sibling in `target_path`'s
/// directory, setting mode `0o755`, syncing to disk, and atomically renaming over `target_path`.
pub fn apply_appimage_in_place(
    installer_path: &Path,
    target_path: &Path,
) -> Result<(), UpdateError> {
    if !target_path.is_absolute() {
        return Err(UpdateError::UnsafePath(
            "AppImage target path must be absolute".into(),
        ));
    }
    let parent = target_path.parent().ok_or_else(|| {
        UpdateError::UnsafePath("AppImage target path has no parent directory".into())
    })?;
    let (tmp_path, mut dst) = create_unique_appimage_temp_file(parent)?;

    struct TempCleanup(Option<PathBuf>);
    impl Drop for TempCleanup {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                let _ = fs::remove_file(p);
            }
        }
    }
    let mut cleanup = TempCleanup(Some(tmp_path.clone()));

    let mut src = File::open(installer_path)?;
    io::copy(&mut src, &mut dst)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        dst.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    dst.flush()?;
    dst.sync_all()?;
    drop(dst);

    fs::rename(&tmp_path, target_path)?;
    cleanup.0 = None;
    Ok(())
}

fn create_unique_appimage_temp_file(parent: &Path) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    let stamp = wall_now_ms();
    for attempt in 0..64u32 {
        let candidate = parent.join(format!(".pylon-update-{pid}-{stamp}-{attempt}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o700);
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique temporary AppImage path",
    ))
}

/// Validates a `.deb` path and returns the arguments to pass to `pkexec`.
pub fn deb_pkexec_args(installer_path: &Path) -> Result<Vec<OsString>, UpdateError> {
    let path_str = installer_path.to_string_lossy();
    if !path_str.starts_with('/') {
        return Err(UpdateError::UnsafePath(
            ".deb installer path must be absolute".into(),
        ));
    }
    if path_str.contains('\0') {
        return Err(UpdateError::UnsafePath(
            ".deb installer path contains NUL byte".into(),
        ));
    }
    let name = installer_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            UpdateError::UnsafePath(".deb installer path has invalid filename".into())
        })?;
    if name.starts_with('-') || !name.ends_with(".deb") {
        return Err(UpdateError::UnsafePath(format!(
            ".deb installer filename must end with .deb and not start with '-': {name:?}"
        )));
    }
    Ok(vec![
        OsString::from("--disable-internal-agent"),
        OsString::from("apt-get"),
        OsString::from("install"),
        OsString::from("-y"),
        installer_path.as_os_str().to_os_string(),
    ])
}

fn posix_single_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// Formats a user-facing banner explaining a `.deb` install failure alongside the manual `sudo`
/// command.
pub fn deb_manual_install_banner(installer_path: &Path, reason: &str) -> String {
    let quoted = posix_single_quote(&installer_path.to_string_lossy());
    format!("{reason}. Install manually by running: sudo apt-get install -y {quoted}")
}

/// Executes `pkexec --disable-internal-agent apt-get install -y <installer_path>`.
pub fn run_deb_install(installer_path: &Path) -> Result<(), String> {
    run_deb_install_with(installer_path, |args| {
        Command::new("pkexec").args(args).status()
    })
}

/// Injectable `.deb` install runner for unit tests.
pub fn run_deb_install_with<F>(installer_path: &Path, run_pkexec: F) -> Result<(), String>
where
    F: FnOnce(&[OsString]) -> io::Result<ExitStatus>,
{
    let args = deb_pkexec_args(installer_path).map_err(|err| err.to_string())?;
    match run_pkexec(&args) {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => {
            let reason = match status.code() {
                Some(126) => "Administrator authentication was cancelled".to_owned(),
                Some(127) => {
                    "Administrator authentication is unavailable (no polkit agent)".to_owned()
                }
                Some(code) => format!("Package installation failed (exit code {code})"),
                None => "Package installation was terminated".to_owned(),
            };
            Err(deb_manual_install_banner(installer_path, &reason))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Err(deb_manual_install_banner(
            installer_path,
            "Could not launch pkexec because it is not installed",
        )),
        Err(err) => Err(deb_manual_install_banner(
            installer_path,
            &format!("Could not launch pkexec ({err})"),
        )),
    }
}

/// Strips the Windows extended-length verbatim prefix (`\\?\`, converting `\\?\UNC\` to `\\`)
/// while preserving path casing and leaving non-verbatim paths unchanged.
///
/// `fs::canonicalize` returns verbatim paths on Windows, which NSIS's `ShellExecuteExW("runas", …)`
/// elevation path for per-machine updates does not handle cleanly.
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if raw
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        let rest = &raw[8..];
        if !rest.is_empty() {
            return PathBuf::from(format!(r"\\{rest}"));
        }
    } else if let Some(rest) = raw.strip_prefix(r"\\?\")
        && !rest.is_empty()
    {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// Builds the NSIS installer arguments for a Windows silent update.
pub fn windows_installer_args(per_machine: bool, restart: bool) -> Vec<&'static str> {
    let mut args = vec!["--updated", "/S"];
    if per_machine {
        args.push("/allusers");
    } else {
        args.push("/currentuser");
    }
    if restart {
        args.push("--force-run");
    }
    args
}

/// Runs the Windows NSIS installer via an injectable spawner.
///
/// For `restart == false` ("install on quit"), spawns the setup process and returns immediately
/// without waiting. For `restart == true` ("Restart & Install"), waits on the setup process: if
/// NSIS proceeds it terminates the supervisor itself, so ANY return from waiting (including exit
/// code 0 when UAC is cancelled) means Pylon was NOT replaced.
pub fn run_windows_install_with<F>(
    installer_path: &Path,
    per_machine: bool,
    restart: bool,
    spawn_and_maybe_wait: F,
) -> WindowsApplyOutcome
where
    F: FnOnce(&Path, &[&str], bool) -> io::Result<Option<ExitStatus>>,
{
    let args = windows_installer_args(per_machine, restart);
    let normalized = strip_windows_verbatim_prefix(installer_path);
    match spawn_and_maybe_wait(&normalized, &args, restart) {
        Ok(None) if !restart => WindowsApplyOutcome::LaunchedNoRestart,
        Ok(Some(_status)) => {
            // Any return on `restart == true` (including exit code 0 on UAC cancel) means the
            // setup did not terminate and replace Pylon.
            WindowsApplyOutcome::DidNotReplace(WINDOWS_UPDATE_CANCELLED_BANNER.to_owned())
        }
        Ok(None) => WindowsApplyOutcome::DidNotReplace(WINDOWS_UPDATE_CANCELLED_BANNER.to_owned()),
        Err(err) => WindowsApplyOutcome::DidNotReplace(format!(
            "Could not start the update installer: {err}"
        )),
    }
}

/// Consumes `<data_dir>/pending-update.json`, re-verifies the installer inside
/// `<data_dir>/updates/`, and applies it for the recorded install kind.
pub fn apply_pending_update(data_dir: &Path, lock: &mut Option<InstanceLock>) -> ApplyOutcome {
    let pending = match consume_pending_update(data_dir) {
        Ok(Some(p)) => p,
        Ok(None) => return ApplyOutcome::NoPendingUpdate,
        Err(err) => {
            return ApplyOutcome::RelaunchOldWithBanner {
                message: format!("Could not read pending update: {err}"),
            };
        }
    };

    let installer = match verify_pending_installer(data_dir, &pending) {
        Ok(path) => path,
        Err(err) => {
            if pending.restart {
                return ApplyOutcome::RelaunchOldWithBanner {
                    message: format!("Could not verify downloaded update: {err}"),
                };
            }
            return ApplyOutcome::DoneNoRestart;
        }
    };

    match &pending.install_kind {
        PendingInstallKind::AppImage { target_path } => {
            match apply_appimage_in_place(&installer, target_path) {
                Ok(()) => {
                    if pending.restart {
                        ApplyOutcome::ExecRestart {
                            program: target_path.clone(),
                        }
                    } else {
                        drop(lock.take());
                        ApplyOutcome::DoneNoRestart
                    }
                }
                Err(err) => {
                    if pending.restart {
                        ApplyOutcome::RelaunchOldWithBanner {
                            message: format!("Could not replace AppImage: {err}"),
                        }
                    } else {
                        ApplyOutcome::DoneNoRestart
                    }
                }
            }
        }
        PendingInstallKind::Deb => match run_deb_install(&installer) {
            Ok(()) => {
                if pending.restart {
                    ApplyOutcome::ExecRestart {
                        program: PathBuf::from(DEB_RELAUNCH_BIN),
                    }
                } else {
                    drop(lock.take());
                    ApplyOutcome::DoneNoRestart
                }
            }
            Err(message) => {
                if pending.restart {
                    ApplyOutcome::RelaunchOldWithBanner { message }
                } else {
                    ApplyOutcome::DoneNoRestart
                }
            }
        },
        PendingInstallKind::WindowsPerUser | PendingInstallKind::WindowsPerMachine => {
            let per_machine = matches!(pending.install_kind, PendingInstallKind::WindowsPerMachine);
            if !pending.restart {
                // Release the single-instance lock before spawning install-on-quit setup so the
                // installer never contends on it, then exit immediately without waiting.
                drop(lock.take());
            }
            let outcome = run_windows_install_with(
                &installer,
                per_machine,
                pending.restart,
                |path, args, should_wait| {
                    let mut child = Command::new(path).args(args).spawn()?;
                    if should_wait {
                        let status = child.wait()?;
                        Ok(Some(status))
                    } else {
                        Ok(None)
                    }
                },
            );
            match outcome {
                WindowsApplyOutcome::LaunchedNoRestart => ApplyOutcome::DoneNoRestart,
                WindowsApplyOutcome::DidNotReplace(message) => {
                    if pending.restart {
                        ApplyOutcome::RelaunchOldWithBanner { message }
                    } else {
                        ApplyOutcome::DoneNoRestart
                    }
                }
            }
        }
    }
}
