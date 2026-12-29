//! Starting the helper so that it cannot outlive this process, and the folder it gets.

use std::{io, path::PathBuf, time::Duration};

use pylon_web_ipc::{Receiver, Sender};

use crate::host::HostConfig;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as system;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as system;

/// The helper's process and its folder.
pub struct Child {
    process: system::Process,
    folder: Folder,
}

impl Child {
    pub fn id(&self) -> u32 {
        self.process.id()
    }

    /// Waits for it to end, ends it and all it started if that takes longer, and has its folder
    /// removed. Its code, if it ended by itself.
    pub fn end(self, wait: Duration) -> Option<i32> {
        let Self {
            mut process,
            folder,
        } = self;
        let code = process.wait(wait);
        process.kill();
        // Windows takes seconds to clear away so many large processes on a slow machine, and their
        // files are held until then. Nobody is to wait for that. Should the client end before it is
        // done, the next one removes the folder.
        if !process.cleared(Duration::from_millis(300)) {
            let clear = move || {
                process.cleared(Duration::from_secs(60));
                drop(folder);
            };
            let thread = std::thread::Builder::new().name("web helper gone".to_owned());
            if let Err(error) = thread.spawn(clear) {
                tracing::warn!(%error, "no thread to clear up after the web helper");
            }
        }
        code
    }
}

pub fn start(config: &HostConfig) -> io::Result<(Child, Sender, Receiver)> {
    let folder = Folder::new()?;
    let arguments = [
        format!("--pylon-profile={}", folder.0.display()),
        format!("--pylon-language={}", config.language),
    ];
    let (process, sender, receiver) = system::start(config, &arguments)?;
    Ok((Child { process, folder }, sender, receiver))
}

const FOLDER: &str = "pylon-web-";

/// A folder for what the browser engine writes for itself (no page's data), gone with its helper.
struct Folder(PathBuf);

impl Folder {
    fn new() -> io::Result<Self> {
        remove_left();
        let us = std::process::id();
        for attempt in 0..1000 {
            let path = std::env::temp_dir().join(format!("{FOLDER}{us}-{attempt}"));
            // New, or nothing: another user may have put something there.
            match system::make_private_folder(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // The last of the engine's processes may still hold a file for a moment.
        for _ in 0..20 {
            match std::fs::remove_dir_all(&self.0) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => return,
            }
        }
        tracing::warn!("the web helper's folder could not be removed");
    }
}

/// Removes the folders of clients that ended without doing so.
fn remove_left() {
    for entry in std::fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let pid = name.to_str().and_then(|name| name.strip_prefix(FOLDER));
        let pid = pid.and_then(|rest| rest.split('-').next()?.parse::<u32>().ok());
        if pid.is_some_and(|pid| !system::is_running(pid)) {
            // Another user's stays: this may not remove it.
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_new_and_goes_with_its_owner() {
        let (first, second) = (Folder::new().unwrap(), Folder::new().unwrap());
        assert_ne!(first.0, second.0);
        std::fs::write(first.0.join("file"), "x").unwrap();
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = first.0.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let path = first.0.clone();
        drop(first);
        assert!(!path.exists() && second.0.exists());
    }

    #[test]
    fn the_folder_of_a_client_that_has_gone_is_removed_and_a_running_ones_stays() {
        // No system gives out this number.
        let left = std::env::temp_dir().join(format!("{FOLDER}4294967294-0"));
        std::fs::create_dir_all(left.join("inner")).unwrap();
        let ours = Folder::new().unwrap();
        remove_left();
        assert!(!left.exists());
        assert!(ours.0.exists());
    }
}
