// Rotating file writer for `tracing_subscriber::fmt` with optional stderr teeing.
//
// Writes to `<data_dir>/logs/client.log` and rotates to `client.log.1` when the active file would
// exceed `MAX_LOG_BYTES` (5 MiB), capping total disk usage at 10 MiB.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use tracing_subscriber::fmt::MakeWriter;

/// Maximum size of the active log file before rotation to `.1` (5 MiB, <= 10 MiB total).
pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

struct FileState {
    path: PathBuf,
    backup_path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    current_len: u64,
}

impl FileState {
    fn open(path: PathBuf, max_bytes: u64) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let backup_path = rotated_path(&path);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let current_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            backup_path,
            max_bytes: max_bytes.max(1),
            file: Some(file),
            current_len,
        })
    }

    fn rotate(&mut self) -> io::Result<()> {
        if let Some(mut file) = self.file.take() {
            let _ = file.flush();
        }
        // Removing any old backup first keeps rename reliable on Windows as well as Linux.
        let _ = fs::remove_file(&self.backup_path);
        if self.path.exists() {
            fs::rename(&self.path, &self.backup_path)?;
        }
        let fresh = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        self.file = Some(fresh);
        self.current_len = 0;
        Ok(())
    }

    fn write_bytes(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.current_len > 0
            && self.current_len.saturating_add(buf.len() as u64) > self.max_bytes
        {
            self.rotate()?;
        }
        if self.file.is_none() {
            let fresh = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.current_len = fresh.metadata().map(|m| m.len()).unwrap_or(0);
            self.file = Some(fresh);
        }
        let file = self.file.as_mut().expect("log file open");
        file.write_all(buf)?;
        self.current_len = self.current_len.saturating_add(buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        Ok(())
    }
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    PathBuf::from(os)
}

/// `MakeWriter` that appends tracing output to a size-capped rotating log file and optionally tees
/// to stderr when attached to an interactive terminal.
#[derive(Clone)]
pub struct RotatingLogWriter {
    state: Arc<Mutex<FileState>>,
    also_stderr: bool,
}

impl RotatingLogWriter {
    /// Opens `<data_dir>/logs/client.log` with the standard 5 MiB rotation limit.
    pub fn open_client_log(data_dir: &Path, also_stderr: bool) -> io::Result<Self> {
        Self::with_limit(
            data_dir.join("logs").join("client.log"),
            MAX_LOG_BYTES,
            also_stderr,
        )
    }

    /// Opens `path` with an explicit byte rotation threshold.
    pub fn with_limit(path: PathBuf, max_bytes: u64, also_stderr: bool) -> io::Result<Self> {
        let state = FileState::open(path, max_bytes)?;
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
            also_stderr,
        })
    }
}

pub struct LogGuard {
    state: Arc<Mutex<FileState>>,
    also_stderr: bool,
}

impl Write for LogGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.also_stderr {
            let _ = io::stderr().write_all(buf);
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.write_bytes(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.also_stderr {
            let _ = io::stderr().flush();
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.flush()
    }
}

impl<'a> MakeWriter<'a> for RotatingLogWriter {
    type Writer = LogGuard;

    fn make_writer(&'a self) -> Self::Writer {
        LogGuard {
            state: Arc::clone(&self.state),
            also_stderr: self.also_stderr,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "pylon-log-{}-{name}-{}",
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
    fn rotates_to_dot_one_at_byte_limit_and_caps_total_disk_usage() {
        let dir = TestDir::new("rotate");
        let log_path = dir.0.join("logs").join("client.log");
        let backup_path = dir.0.join("logs").join("client.log.1");
        let limit = 128u64;
        let writer = RotatingLogWriter::with_limit(log_path.clone(), limit, false).unwrap();

        // Write enough lines to trigger multiple rotations.
        for i in 0..30 {
            let mut guard = writer.make_writer();
            writeln!(guard, "line-{i:02}-padding-0123456789abcdef").unwrap();
            guard.flush().unwrap();
        }

        assert!(log_path.exists(), "active log must exist");
        assert!(backup_path.exists(), "rotated backup log must exist");

        let active_len = fs::metadata(&log_path).unwrap().len();
        let backup_len = fs::metadata(&backup_path).unwrap().len();
        assert!(
            active_len <= limit,
            "active log exceeded limit: {active_len}"
        );
        assert!(
            backup_len <= limit,
            "backup log exceeded limit: {backup_len}"
        );
        assert!(
            active_len + backup_len <= limit * 2,
            "combined size exceeded 2x limit: {}",
            active_len + backup_len
        );

        let active_text = fs::read_to_string(&log_path).unwrap();
        assert!(
            active_text.contains("line-29"),
            "most recent line must be in active log: {active_text}"
        );
    }
}
