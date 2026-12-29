// Single-instance advisory file lock for a client data directory, and the handoff from a second
// start to the instance that runs (`hand_off`, `InstanceListener`).
//
// Held by the supervisor for its entire lifetime and released automatically by the OS when the
// process exits or is killed. Using a separate `--data-dir` obtains an independent lock.

use std::{
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

mod handoff;
mod invite;

pub use handoff::{FocusRequest, HandOffError, InstanceListener, SecondStart, hand_off};
pub use invite::Invite;

/// File name of the exclusive lock inside the program's data directory.
pub const LOCK_FILE: &str = "client.lock";

/// Reason acquiring the single-instance lock failed.
#[derive(Debug)]
pub enum InstanceError {
    AlreadyRunning,
    Io(io::Error),
}

impl fmt::Display for InstanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => f.write_str("another instance is already running"),
            Self::Io(err) => write!(f, "failed to acquire instance lock: {err}"),
        }
    }
}

impl std::error::Error for InstanceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::AlreadyRunning => None,
            Self::Io(err) => Some(err),
        }
    }
}

/// Exclusive lock handle kept open for the lifetime of the running supervisor.
pub struct InstanceLock {
    _file: File,
    path: PathBuf,
}

impl InstanceLock {
    /// Attempts to acquire the exclusive lock `<data_dir>/client.lock` without blocking.
    pub fn try_acquire(data_dir: &Path) -> Result<Self, InstanceError> {
        fs::create_dir_all(data_dir).map_err(InstanceError::Io)?;
        let path = data_dir.join(LOCK_FILE);
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(InstanceError::Io)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file, path }),
            Err(TryLockError::WouldBlock) => Err(InstanceError::AlreadyRunning),
            Err(TryLockError::Error(err)) => Err(InstanceError::Io(err)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "pylon-inst-{}-{name}-{}",
                std::process::id(),
                crate::crash::wall_now_ms()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exclusive_lock_blocks_second_acquire_until_released() {
        let dir = TestDir::new("exclusive");
        let first = InstanceLock::try_acquire(&dir.0).expect("first lock succeeds");
        assert_eq!(first.path(), dir.0.join(LOCK_FILE));

        let second = InstanceLock::try_acquire(&dir.0);
        assert!(matches!(second, Err(InstanceError::AlreadyRunning)));

        drop(first);

        // A process that another test starts at this moment has a copy of every open file until it
        // runs its program, the released lock's among them.
        let deadline = Instant::now() + Duration::from_secs(5);
        let third = loop {
            match InstanceLock::try_acquire(&dir.0) {
                Err(InstanceError::AlreadyRunning) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                taken => break taken.expect("lock succeeds after drop"),
            }
        };
        assert_eq!(third.path(), dir.0.join(LOCK_FILE));
    }

    #[test]
    fn distinct_data_directories_hold_independent_locks() {
        let dir_a = TestDir::new("dir-a");
        let dir_b = TestDir::new("dir-b");
        let _lock_a = InstanceLock::try_acquire(&dir_a.0).expect("lock a succeeds");
        let _lock_b = InstanceLock::try_acquire(&dir_b.0).expect("lock b succeeds");
    }
}
