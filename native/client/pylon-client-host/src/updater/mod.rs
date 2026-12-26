//! Native auto-updater core: install-kind detection, signed manifest fetching and verification,
//! streaming SHA-256-verified package downloads, cache pruning, and supervisor-side update apply.

pub mod apply;
pub mod download;
pub mod install;
pub mod manifest;

use std::{fmt, io};

pub use apply::{
    ApplyOutcome, PENDING_UPDATE_FILE, PendingInstallKind, PendingUpdate, WindowsApplyOutcome,
    apply_appimage_in_place, apply_pending_update, consume_pending_update,
    deb_manual_install_banner, deb_pkexec_args, run_deb_install, run_deb_install_with,
    run_windows_install_with, verify_pending_installer, windows_installer_args,
    write_pending_update,
};
pub use download::{
    DownloadProgress, download_release_file, prune_updates_dir, safe_filename_from_url,
    updates_dir, verify_file_sha256_and_size,
};
pub use install::{InstallKind, detect_install_kind, detect_install_kind_with};
pub use manifest::{
    DEFAULT_UPDATE_BASE_URL, GITHUB_REPO_PREFIX, MAX_INSTALLER_BYTES, MAX_MANIFEST_BYTES,
    MAX_SIGNATURE_BYTES, RELEASES_PAGE_URL, ReleaseFile, ReleaseFiles, SUPPORTED_MANIFEST_SCHEMA,
    UPDATE_TEST_PUBKEY_ENV_VAR, UPDATE_URL_ENV_VAR, UPDATE_VERIFYING_KEY, UpdateCheckResult,
    UpdateManifest, UpdaterConfig, check_for_update, verify_and_parse_manifest,
};
pub use semver::Version;

/// Prefix placed on `--banner` messages produced when an update fails or is cancelled so the
/// relaunched worker surfaces an update error banner rather than a crash-recovery banner.
pub const UPDATE_FAILED_BANNER_PREFIX: &str = "Update failed: ";

/// Formats a supervisor `--banner` payload for a failed or cancelled update apply.
pub fn format_update_failed_banner(detail: &str) -> String {
    let trimmed = detail.trim();
    if trimmed.starts_with(UPDATE_FAILED_BANNER_PREFIX) {
        trimmed.to_owned()
    } else {
        format!("{UPDATE_FAILED_BANNER_PREFIX}{trimmed}")
    }
}

/// Extracts the human-readable error message from a `--banner` argument if it came from a failed
/// update apply.
pub fn parse_update_failed_banner(banner: &str) -> Option<&str> {
    banner.strip_prefix(UPDATE_FAILED_BANNER_PREFIX)
}

/// Errors produced by manifest verification, downloading, or applying updates.
#[derive(Debug)]
pub enum UpdateError {
    /// Compiled-in or configured Ed25519 verifying key is unset (all zeros) or invalid.
    UnconfiguredKey,
    /// Ed25519 signature over the raw manifest bytes failed verification or was malformed.
    InvalidSignature,
    /// Manifest JSON could not be parsed after signature verification succeeded.
    InvalidManifest(String),
    /// A URL in the configuration or manifest violated the GitHub Releases origin/version policy.
    InvalidUrl(String),
    /// Network or HTTP client failure.
    Http(String),
    /// Server returned a non-2xx HTTP status code.
    HttpStatus(u16),
    /// Response exceeded the permitted byte limit.
    ResponseTooLarge { limit: u64 },
    /// Downloaded or on-disk file size did not match the signed manifest.
    SizeMismatch { expected: u64, actual: u64 },
    /// Downloaded or on-disk SHA-256 digest did not match the signed manifest.
    HashMismatch { expected: String, actual: String },
    /// Installer path escaped `<data_dir>/updates/` or was invalid for the target install kind.
    UnsafePath(String),
    /// Download was cancelled before completion.
    Cancelled,
    /// Filesystem I/O failure.
    Io(io::Error),
    /// Platform installer execution failed.
    ApplyFailed(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnconfiguredKey => {
                f.write_str("update verification key is not configured for this build")
            }
            Self::InvalidSignature => f.write_str("update manifest signature verification failed"),
            Self::InvalidManifest(msg) => write!(f, "invalid update manifest: {msg}"),
            Self::InvalidUrl(msg) => write!(f, "disallowed update URL: {msg}"),
            Self::Http(msg) => write!(f, "update request failed: {msg}"),
            Self::HttpStatus(code) => write!(f, "update server returned HTTP {code}"),
            Self::ResponseTooLarge { limit } => {
                write!(f, "update response exceeded {limit} byte limit")
            }
            Self::SizeMismatch { expected, actual } => {
                write!(
                    f,
                    "downloaded update size mismatch (expected {expected} bytes, got {actual})"
                )
            }
            Self::HashMismatch { .. } => {
                f.write_str("downloaded update SHA-256 checksum did not match manifest")
            }
            Self::UnsafePath(msg) => write!(f, "unsafe update path: {msg}"),
            Self::Cancelled => f.write_str("update download cancelled"),
            Self::Io(err) => write!(f, "update I/O error: {err}"),
            Self::ApplyFailed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for UpdateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for UpdateError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
