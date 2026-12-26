//! Installation-kind detection for the native auto-updater.
//!
//! Priority order:
//! 1. Nix: executable path starts with `/nix/store/`.
//! 2. AppImage: `$APPIMAGE` is an absolute path without NUL bytes AND canonicalized exe lies
//!    inside canonicalized `$APPDIR`.
//! 3. `.deb`: executable is `/opt/Pylon/pylon` AND `dpkg -s pylon` reports installed.
//! 4. Windows: executable folder matches `HKCU` (`WindowsPerUser`) or `HKLM` (`WindowsPerMachine`)
//!    `InstallLocation` via normalized case-insensitive comparison.
//! 5. Other: `Unsupported` (notify-only).

use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{crash::wall_now_ms, windows_install::WindowsInstallScope};

/// Installed path of the Debian package executable.
pub const DEB_EXE_PATH: &str = "/opt/Pylon/pylon";

/// How this Pylon binary was installed and whether it can self-update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstallKind {
    Nix,
    AppImage {
        appimage_path: PathBuf,
        writable: bool,
    },
    Deb,
    WindowsPerUser,
    WindowsPerMachine,
    Unsupported,
}

impl InstallKind {
    /// Whether this installation can download and apply an update automatically.
    pub fn can_auto_install(&self) -> bool {
        matches!(
            self,
            Self::AppImage { writable: true, .. }
                | Self::Deb
                | Self::WindowsPerUser
                | Self::WindowsPerMachine
        )
    }

    /// Human-readable explanation when an AppImage lives in a read-only directory.
    pub fn read_only_reason(&self) -> Option<String> {
        match self {
            Self::AppImage {
                appimage_path,
                writable: false,
            } => {
                let dir = appimage_path
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| appimage_path.display().to_string());
                Some(format!(
                    "Cannot update automatically because the AppImage folder ({dir}) is not writable."
                ))
            }
            _ => None,
        }
    }

    /// Manifest `files` entry corresponding to this installation kind, if any.
    pub fn platform_file_key(&self) -> Option<&'static str> {
        match self {
            Self::AppImage { .. } => Some("appimage"),
            Self::Deb => Some("deb"),
            Self::WindowsPerUser | Self::WindowsPerMachine => Some("windows"),
            Self::Nix | Self::Unsupported => None,
        }
    }
}

/// Detects the installation kind of the currently running executable.
pub fn detect_install_kind() -> InstallKind {
    let Ok(exe) = std::env::current_exe() else {
        return InstallKind::Unsupported;
    };
    let appimage = std::env::var("APPIMAGE").ok();
    let appdir = std::env::var("APPDIR").ok();
    let windows_scope = crate::windows_install::detect_windows_install_for_exe(&exe);
    detect_install_kind_with(
        &exe,
        appimage.as_deref(),
        appdir.as_deref(),
        |path| fs::canonicalize(path).ok(),
        probe_dir_writable,
        dpkg_pylon_installed,
        windows_scope,
    )
}

/// Injectable installation-kind detector for unit tests across all platforms.
pub fn detect_install_kind_with<C, W, D>(
    exe_path: &Path,
    appimage_env: Option<&str>,
    appdir_env: Option<&str>,
    mut canonicalize: C,
    mut is_dir_writable: W,
    dpkg_installed: D,
    windows_scope: Option<WindowsInstallScope>,
) -> InstallKind
where
    C: FnMut(&Path) -> Option<PathBuf>,
    W: FnMut(&Path) -> bool,
    D: FnOnce() -> bool,
{
    let canon_exe = canonicalize(exe_path);

    // 1. Nix store installs are always notify-only (updated through the flake).
    if is_nix_store_path(exe_path) || canon_exe.as_deref().is_some_and(is_nix_store_path) {
        return InstallKind::Nix;
    }

    // 2. AppImage: `$APPIMAGE` must be an absolute path without NUL bytes AND the canonicalized
    // executable must lie inside the canonicalized `$APPDIR` (prevents inherited `$APPIMAGE` from
    // another AppImage from hijacking updates).
    if let (Some(appimage), Some(appdir)) = (appimage_env, appdir_env)
        && is_valid_abs_unix_or_native_path(appimage)
        && is_valid_abs_unix_or_native_path(appdir)
        && let (Some(canon_exe_path), Some(canon_appdir)) =
            (canon_exe.as_deref(), canonicalize(Path::new(appdir)))
        && canon_appdir.parent().is_some()
        && canon_exe_path.starts_with(&canon_appdir)
    {
        let appimage_path = PathBuf::from(appimage);
        if let (Some(parent), Some(_file_name)) =
            (appimage_path.parent(), appimage_path.file_name())
        {
            let writable = is_dir_writable(parent);
            return InstallKind::AppImage {
                appimage_path,
                writable,
            };
        }
    }

    // 3. `.deb`: executable is `/opt/Pylon/pylon` and `dpkg -s pylon` reports installed.
    let deb_path = Path::new(DEB_EXE_PATH);
    let is_deb_exe = exe_path == deb_path || canon_exe.as_deref() == Some(deb_path);
    if is_deb_exe && dpkg_installed() {
        return InstallKind::Deb;
    }

    // 4. Windows NSIS install (per-user or per-machine).
    if let Some(scope) = windows_scope {
        return match scope {
            WindowsInstallScope::PerUser => InstallKind::WindowsPerUser,
            WindowsInstallScope::PerMachine => InstallKind::WindowsPerMachine,
        };
    }

    // 5. Fallback: development builds and unknown packaging are notify-only.
    InstallKind::Unsupported
}

fn is_nix_store_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with("/nix/store/")
}

fn is_valid_abs_unix_or_native_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') {
        return false;
    }
    raw.starts_with('/') || Path::new(raw).is_absolute()
}

/// Checks whether `dir` is writable by creating and immediately deleting a unique probe file.
fn probe_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(
        ".pylon-update-probe-{}-{}",
        std::process::id(),
        wall_now_ms()
    ));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn dpkg_pylon_installed() -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::process::Command;

        let Ok(output) = Command::new("dpkg").args(["-s", "pylon"]).output() else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        stdout
            .lines()
            .any(|line| line.trim() == "Status: install ok installed")
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}
