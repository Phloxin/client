//! Streaming SHA-256-verified installer download and startup cache pruning.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    MAX_INSTALLER_BYTES, ReleaseFile, UpdateError, UpdaterConfig,
    manifest::{build_http_client, validate_base_url, validate_release_file_url},
};

/// Subdirectory inside the client data directory where verified update installers are staged.
pub const UPDATES_SUBDIR: &str = "updates";

/// Extension for sidecar metadata tracking the version of each cached installer for pruning.
const META_SUFFIX: &str = ".meta.json";

/// Read timeout per HTTP chunk during package download.
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Streaming progress reported while downloading an update package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DownloadMetadata {
    version: Version,
    sha256: String,
    size: u64,
}

/// Returns `<data_dir>/updates`.
pub fn updates_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(UPDATES_SUBDIR)
}

/// Extracts and validates a safe single filename from a release download URL.
pub fn safe_filename_from_url(url: &str) -> Result<String, UpdateError> {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let (_, after_scheme) = without_query
        .split_once("://")
        .ok_or_else(|| UpdateError::UnsafePath("URL is missing a scheme".into()))?;
    let (_, path) = after_scheme
        .split_once('/')
        .ok_or_else(|| UpdateError::UnsafePath("URL has no path".into()))?;
    let name = path
        .rsplit('/')
        .next()
        .ok_or_else(|| UpdateError::UnsafePath("URL has no filename".into()))?;

    validate_safe_filename(name)?;
    Ok(name.to_owned())
}

fn validate_safe_filename(name: &str) -> Result<(), UpdateError> {
    if name.is_empty()
        || name.len() > 200
        || name == "."
        || name == ".."
        || name.starts_with('.')
        || name.starts_with('-')
        || name.contains("..")
        || name.contains(['/', '\\', '\0', ':'])
        || !name.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return Err(UpdateError::UnsafePath(format!(
            "disallowed update filename: {name:?}"
        )));
    }
    Ok(())
}

/// Ensures a `.part` file is deleted on any early error, cancellation, or panic.
struct PartGuard {
    path: Option<PathBuf>,
}

impl PartGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Streams a signed release file to `<data_dir>/updates/<filename>.part`, computing SHA-256 and
/// exact byte count on the fly, and atomically renames it into place only when both match.
pub async fn download_release_file<F>(
    config: &UpdaterConfig,
    data_dir: &Path,
    version: &Version,
    file: &ReleaseFile,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<PathBuf, UpdateError>
where
    F: FnMut(DownloadProgress),
{
    if file.size == 0 || file.size > MAX_INSTALLER_BYTES {
        return Err(UpdateError::InvalidManifest(format!(
            "invalid installer size {}",
            file.size
        )));
    }
    if file.sha256.len() != 64 || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::InvalidManifest(
            "expected sha256 must be 64 hexadecimal characters".into(),
        ));
    }
    let expected_sha256 = file.sha256.to_ascii_lowercase();
    let base = validate_base_url(config)?;
    validate_release_file_url(&file.url, version, &base, config.allow_insecure_test_feed)?;
    let filename = safe_filename_from_url(&file.url)?;

    let dir = updates_dir(data_dir);
    fs::create_dir_all(&dir)?;

    let final_path = dir.join(&filename);
    // Reject symlinks and non-regular files at the destination; reuse an existing regular file
    // only if its size and SHA-256 still verify cleanly on disk.
    match fs::symlink_metadata(&final_path) {
        Ok(meta) if meta.file_type().is_file() => {
            if verify_file_sha256_and_size(&final_path, &expected_sha256, file.size).is_ok() {
                let _ =
                    write_download_metadata(&dir, &filename, version, &expected_sha256, file.size);
                on_progress(DownloadProgress {
                    downloaded: file.size,
                    total: file.size,
                });
                return Ok(final_path);
            }
        }
        Ok(_) => {
            return Err(UpdateError::UnsafePath(format!(
                "update destination {} is not a regular file",
                final_path.display()
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(UpdateError::Io(err)),
    }

    let part_path = dir.join(format!("{filename}.part"));
    match fs::symlink_metadata(&part_path) {
        Ok(meta) if meta.file_type().is_file() => {
            fs::remove_file(&part_path)?;
        }
        Ok(_) => {
            return Err(UpdateError::UnsafePath(format!(
                "refusing to write update through non-regular file at {}",
                part_path.display()
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(UpdateError::Io(err)),
    }
    let mut part_guard = PartGuard::new(part_path.clone());

    let client = build_http_client(
        None,
        config.allow_insecure_test_feed,
        None,
        Some(DOWNLOAD_READ_TIMEOUT),
    )?;
    let mut resp = client
        .get(&file.url)
        .send()
        .await
        .map_err(|err| UpdateError::Http(err.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(UpdateError::HttpStatus(status.as_u16()));
    }
    if let Some(cl) = resp.content_length()
        && cl > file.size
    {
        return Err(UpdateError::SizeMismatch {
            expected: file.size,
            actual: cl,
        });
    }

    let mut out = open_private_file(&part_path)?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| UpdateError::Http(err.to_string()))?
    {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            drop(out);
            return Err(UpdateError::Cancelled);
        }
        let next_written = written.saturating_add(chunk.len() as u64);
        if next_written > file.size {
            drop(out);
            return Err(UpdateError::SizeMismatch {
                expected: file.size,
                actual: next_written,
            });
        }
        out.write_all(&chunk)?;
        hasher.update(&chunk);
        written = next_written;
        on_progress(DownloadProgress {
            downloaded: written,
            total: file.size,
        });
    }

    if written != file.size {
        drop(out);
        return Err(UpdateError::SizeMismatch {
            expected: file.size,
            actual: written,
        });
    }

    let actual_sha256 = hex::encode(hasher.finalize());
    if !constant_time_eq(actual_sha256.as_bytes(), expected_sha256.as_bytes()) {
        drop(out);
        return Err(UpdateError::HashMismatch {
            expected: expected_sha256,
            actual: actual_sha256,
        });
    }

    out.flush()?;
    out.sync_all()?;
    drop(out);

    fs::rename(&part_path, &final_path)?;
    part_guard.disarm();

    let _ = write_download_metadata(&dir, &filename, version, &expected_sha256, file.size);
    Ok(final_path)
}

/// Streams `path` in 64 KiB chunks to verify its exact byte length and SHA-256 digest.
pub fn verify_file_sha256_and_size(
    path: &Path,
    expected_sha256: &str,
    expected_size: u64,
) -> Result<(), UpdateError> {
    if expected_sha256.len() != 64 || !expected_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::InvalidManifest(
            "expected sha256 must be 64 hexadecimal characters".into(),
        ));
    }
    let expected_lower = expected_sha256.to_ascii_lowercase();
    let symlink_meta = fs::symlink_metadata(path)?;
    if !symlink_meta.file_type().is_file() {
        return Err(UpdateError::UnsafePath(
            "installer is not a regular file".into(),
        ));
    }
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(UpdateError::UnsafePath(
            "installer is not a regular file".into(),
        ));
    }
    if meta.len() != expected_size {
        return Err(UpdateError::SizeMismatch {
            expected: expected_size,
            actual: meta.len(),
        });
    }
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > expected_size {
            return Err(UpdateError::SizeMismatch {
                expected: expected_size,
                actual: total,
            });
        }
        hasher.update(&buf[..n]);
    }
    if total != expected_size {
        return Err(UpdateError::SizeMismatch {
            expected: expected_size,
            actual: total,
        });
    }
    let actual = hex::encode(hasher.finalize());
    if !constant_time_eq(actual.as_bytes(), expected_lower.as_bytes()) {
        return Err(UpdateError::HashMismatch {
            expected: expected_lower,
            actual,
        });
    }
    Ok(())
}

/// Removes stale `.part` / `.tmp` files and any cached installer whose version is `<= current_version`.
pub fn prune_updates_dir(data_dir: &Path, current_version: &Version) -> io::Result<()> {
    let dir = updates_dir(data_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };

    let mut meta_files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".part") || name.ends_with(".tmp") {
            let _ = fs::remove_file(&path);
            continue;
        }
        if name.ends_with(META_SUFFIX) {
            meta_files.push((name, path));
            continue;
        }
        let is_regular_file = fs::symlink_metadata(&path)
            .ok()
            .is_some_and(|meta| meta.file_type().is_file());
        if !is_regular_file {
            continue;
        }
        let meta_path = dir.join(format!("{name}{META_SUFFIX}"));
        let file_version =
            read_metadata_version(&meta_path).or_else(|| extract_version_from_filename(&name));
        if let Some(ver) = file_version
            && ver <= *current_version
        {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(&meta_path);
        }
    }

    // Remove orphaned `.meta.json` sidecars whose installer file no longer exists.
    for (name, path) in meta_files {
        if let Some(base) = name.strip_suffix(META_SUFFIX)
            && !dir.join(base).exists()
        {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

fn read_metadata_version(meta_path: &Path) -> Option<Version> {
    let bytes = fs::read(meta_path).ok()?;
    let meta: DownloadMetadata = serde_json::from_slice(&bytes).ok()?;
    Some(meta.version)
}

fn write_download_metadata(
    dir: &Path,
    filename: &str,
    version: &Version,
    sha256: &str,
    size: u64,
) -> io::Result<()> {
    let meta = DownloadMetadata {
        version: version.clone(),
        sha256: sha256.to_owned(),
        size,
    };
    let bytes = serde_json::to_vec(&meta).map_err(io::Error::other)?;
    let target = dir.join(format!("{filename}{META_SUFFIX}"));
    if let Ok(meta) = fs::symlink_metadata(&target)
        && !meta.file_type().is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "metadata target is not a regular file",
        ));
    }
    let tmp = dir.join(format!("{filename}{META_SUFFIX}.tmp"));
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

/// Best-effort extraction of a `semver::Version` embedded in an installer filename such as
/// `pylon-0.2.1.AppImage`, `pylon_0.2.1_amd64.deb`, `pylon-0.2.1-setup.exe`, or
/// `Pylon-Setup-0.2.1-rc.1.exe`.
pub(crate) fn extract_version_from_filename(name: &str) -> Option<Version> {
    let stripped = name
        .strip_suffix(".AppImage")
        .or_else(|| name.strip_suffix(".deb"))
        .or_else(|| name.strip_suffix("-setup.exe"))
        .or_else(|| name.strip_suffix("-Setup.exe"))
        .or_else(|| name.strip_suffix(".exe"))
        .unwrap_or(name);

    // Try every token separated by `-` or `_`, and also re-join prerelease suffix after `-`.
    let bytes = stripped.as_bytes();
    for i in 0..bytes.len() {
        let starts_boundary = i == 0 || matches!(bytes[i - 1], b'-' | b'_' | b'v' | b'V');
        if !starts_boundary || !bytes[i].is_ascii_digit() {
            continue;
        }
        // Take longest prefix of digits, '.', '-', ASCII alphanumerics that parses as semver.
        let slice = &stripped[i..];
        let mut end = slice.len();
        while end > 0 {
            let candidate = &slice[..end];
            let trimmed = candidate.trim_end_matches(['.', '-', '_']);
            if !trimmed.is_empty()
                && let Ok(ver) = Version::parse(trimmed)
            {
                return Some(ver);
            }
            // Trim back to next separator.
            if let Some(pos) = trimmed.rfind(['_', '-']) {
                end = pos;
            } else {
                break;
            }
        }
    }
    None
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Removes an existing regular file at `path` while refusing to unlink or follow symlinks or
/// non-regular files.
pub(crate) fn remove_stale_regular_file(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => fs::remove_file(path),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to overwrite non-regular temporary file",
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub(crate) fn open_private_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_version_from_filename_handles_setup_exe_and_prereleases() {
        assert_eq!(
            extract_version_from_filename("pylon-0.2.1-setup.exe"),
            Some(Version::new(0, 2, 1))
        );
        assert_eq!(
            extract_version_from_filename("pylon-0.2.1-Setup.exe"),
            Some(Version::new(0, 2, 1))
        );
        assert_eq!(
            extract_version_from_filename("pylon-0.2.1-rc.1-setup.exe"),
            Some(Version::parse("0.2.1-rc.1").unwrap())
        );
        assert_eq!(
            extract_version_from_filename("Pylon-Setup-0.2.1-rc.1.exe"),
            Some(Version::parse("0.2.1-rc.1").unwrap())
        );
        assert_eq!(
            extract_version_from_filename("pylon-0.2.1.AppImage"),
            Some(Version::new(0, 2, 1))
        );
        assert_eq!(
            extract_version_from_filename("pylon_0.2.1_amd64.deb"),
            Some(Version::new(0, 2, 1))
        );
    }
}
