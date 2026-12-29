// Rotating file writer for `tracing_subscriber::fmt` with optional stderr teeing.
//
// Writes to `<data_dir>/logs/client.log` and rotates to `client.log.1` when the active file would
// exceed `MAX_LOG_BYTES` (5 MiB), capping total disk usage at 10 MiB. Secrets are taken out of every
// line on its way in. `export_logs` makes one file of all that is there, for the user to hand on.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

use tracing_subscriber::fmt::MakeWriter;

use crate::redact::redact;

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

/// The logs this process writes: an export keeps the writer waiting while it reads.
static OPEN_LOGS: Mutex<Vec<Weak<Mutex<FileState>>>> = Mutex::new(Vec::new());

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
        let state = Arc::new(Mutex::new(FileState::open(path, max_bytes)?));
        let mut open = OPEN_LOGS.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|log| log.strong_count() > 0);
        open.push(Arc::downgrade(&state));
        Ok(Self { state, also_stderr })
    }
}

pub struct LogGuard {
    state: Arc<Mutex<FileState>>,
    also_stderr: bool,
}

impl Write for LogGuard {
    /// `tracing_subscriber` hands over each event whole, so no secret is split between two calls.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        let clean = redact(&text);
        if self.also_stderr {
            let _ = io::stderr().write_all(clean.as_bytes());
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.write_bytes(clean.as_bytes())?;
        Ok(buf.len())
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

// ── Export ─────────────────────────────────────────────────────────────────

/// What there may be in the log folder, the oldest first.
const EXPORTED: [&str; 4] = [
    "client-supervisor.log",
    "client-crash-last.log",
    "client.log.1",
    "client.log",
];

/// The name offered for an export: `pylon-diagnostics-2026-12-24.log`.
pub fn export_name(unix_ms: u64) -> String {
    format!("pylon-diagnostics-{}.log", &utc(unix_ms)[..10])
}

/// Writes all logs under `data_dir` into the one file `dest`, which is replaced if it is there.
/// The error is what to tell the user.
pub fn export_logs(
    data_dir: &Path,
    dest: &Path,
    version: &str,
    unix_ms: u64,
) -> Result<(), String> {
    let folder = data_dir.join("logs");
    if is_inside(dest, &folder) {
        return Err("Choose a location outside Pylon’s internal log folder.".into());
    }
    let mut text = format!(
        "Pylon debug logs\nExported: {}\nVersion: {version}\nPlatform: {} {}\n\n",
        utc(unix_ms),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    for (name, bytes) in read_logs(&folder).map_err(|err| err.to_string())? {
        text.push_str(&format!("===== {name} =====\n"));
        // Once more: a file may be older than the rules its lines were written by.
        text.push_str(redact(&String::from_utf8_lossy(&bytes)).trim_end());
        text.push_str("\n\n");
    }
    write_private(dest, text.as_bytes()).map_err(|err| err.to_string())
}

/// Every log that is there, all as they were at one moment.
fn read_logs(folder: &Path) -> io::Result<Vec<(&'static str, Vec<u8>)>> {
    let current = folder.join("client.log");
    let open: Vec<_> = OPEN_LOGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    // Nothing is written, and no file changes its name, until these are let go.
    let _held: Vec<_> = open
        .iter()
        .map(|log| log.lock().unwrap_or_else(|e| e.into_inner()))
        .filter(|log| log.path == current)
        .collect();
    let mut logs = Vec::new();
    for name in EXPORTED {
        match fs::read(folder.join(name)) {
            Ok(bytes) => logs.push((name, bytes)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(logs)
}

fn is_inside(file: &Path, folder: &Path) -> bool {
    let Some(parent) = file.parent() else {
        return false;
    };
    match (parent.canonicalize(), folder.canonicalize()) {
        (Ok(parent), Ok(folder)) => parent.starts_with(folder),
        _ => parent.starts_with(folder),
    }
}

/// Only the user may read a file that is made here. On Windows the folder's own rights hold.
fn write_private(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(dest)?;
    file.write_all(bytes)?;
    file.flush()
}

/// `2026-12-24T05:06:07Z`.
fn utc(unix_ms: u64) -> String {
    let seconds = unix_ms / 1000;
    let (days, of_day) = (seconds / 86_400, seconds % 86_400);
    // Counted in eras of 400 years that begin on a 1st of March, so that a leap day is a year's last.
    let days = days + 719_468;
    let (era, day_of_era) = (days / 146_097, days % 146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * from_march + 2) / 5 + 1;
    let month = if from_march < 10 {
        from_march + 3
    } else {
        from_march - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day / 60 % 60,
        of_day % 60
    )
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

    #[test]
    fn no_secret_that_is_logged_is_in_the_file_or_in_its_export() {
        let dir = TestDir::new("secrets");
        let writer = RotatingLogWriter::open_client_log(&dir.0, false).unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(writer)
            .with_ansi(false)
            .finish();
        const SECRETS: [&str; 7] = [
            "acc-3f9a77",
            "ref-81bd02",
            "tick-55e0c1",
            "hunter two!",
            "dXNlcjpwYXNz",
            "ABCDEFGHJK",
            "MNPQ-RSTU-VWXY",
        ];
        let [access, refresh, ticket, password, basic, invite, reset] = SECRETS;
        #[derive(Debug)]
        #[allow(dead_code)] // Read by `Debug`.
        struct SignIn {
            password: String,
            refresh_token: Option<String>,
            invite: Option<String>,
        }
        let sign_in = SignIn {
            password: password.into(),
            refresh_token: Some(refresh.into()),
            invite: Some(invite.into()),
        };
        let body = format!(
            r#"{{"token":"{access}","refresh_token":"{refresh}","password":"{password}","ticket":"{ticket}","code":"{reset}"}}"#
        );
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("kept: the first line");
            tracing::info!(token = access, refresh_token = %refresh, "fields");
            tracing::info!(password, ticket, invite, reset_code = reset, "more fields");
            tracing::warn!("Authorization: Bearer {access}");
            tracing::warn!("Authorization: Basic {basic}");
            tracing::warn!(authorization = %format!("Basic {basic}"), "a header");
            tracing::error!(?sign_in, "refused");
            tracing::error!(body, "refused");
            tracing::error!("refused: {body}\nand {body:?}");
            tracing::info!("GET wss://host/voice?ticket={ticket}&v=2 failed");
            tracing::info!("opened pylon://join?host=a.example&code={invite}");
            tracing::info!("the invite {invite} and the reset code {reset} were used");
            tracing::info!("kept: the last line");
        });

        let dest = dir.0.join("export.log");
        export_logs(&dir.0, &dest, "1.2.3", 0).unwrap();
        for file in [dir.0.join("logs").join("client.log"), dest] {
            let text = fs::read_to_string(&file).unwrap();
            for secret in SECRETS {
                assert!(!text.contains(secret), "{secret:?} is in {text}");
            }
            assert!(text.contains("kept: the first line") && text.contains("kept: the last line"));
            assert_eq!(
                text.lines().filter(|line| line.contains("refused")).count(),
                3
            );
        }
    }

    #[test]
    fn an_export_holds_every_log_in_order_and_is_for_the_user_alone() {
        let dir = TestDir::new("export");
        let logs = dir.0.join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("client.log"), "now\n").unwrap();
        fs::write(logs.join("client.log.1"), "before token=abc\n").unwrap();
        fs::write(logs.join("client-crash-last.log"), "payload: boom\n").unwrap();
        fs::write(logs.join("something-else"), "not ours").unwrap();
        let dest = dir.0.join("out.log");
        export_logs(&dir.0, &dest, "1.2.3", 1_700_000_000_000).unwrap();
        let platform = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
        let expected = format!(
            "Pylon debug logs\nExported: 2023-11-14T22:13:20Z\nVersion: 1.2.3\nPlatform: {platform}\n\n\
             ===== client-crash-last.log =====\npayload: boom\n\n\
             ===== client.log.1 =====\nbefore token=[REDACTED]\n\n\
             ===== client.log =====\nnow\n\n"
        );
        assert_eq!(fs::read_to_string(&dest).unwrap(), expected);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&dest).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn an_export_into_the_log_folder_is_refused_and_leaves_the_logs() {
        let dir = TestDir::new("inside");
        let logs = dir.0.join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("client.log"), "now\n").unwrap();
        for dest in [
            logs.join("client.log"),
            logs.join("new.log"),
            dir.0
                .join("logs")
                .join("..")
                .join("logs")
                .join("client.log"),
        ] {
            assert_eq!(
                export_logs(&dir.0, &dest, "1", 0).unwrap_err(),
                "Choose a location outside Pylon’s internal log folder."
            );
        }
        assert_eq!(
            fs::read_to_string(logs.join("client.log")).unwrap(),
            "now\n"
        );
        assert!(!logs.join("new.log").exists());
        assert!(export_logs(&dir.0, &dir.0.join("none").join("a.log"), "1", 0).is_err());
    }

    #[test]
    fn an_export_while_lines_are_written_misses_none_between_its_first_and_last() {
        let dir = TestDir::new("while-writing");
        let path = dir.0.join("logs").join("client.log");
        // So small that the file changes its name many times during the test.
        let writer = RotatingLogWriter::with_limit(path, 4096, false).unwrap();
        let line = |n: u32| format!("line {n:08}\n");
        writer.make_writer().write_all(line(0).as_bytes()).unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut n = 1;
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    writer.make_writer().write_all(line(n).as_bytes()).unwrap();
                    n += 1;
                }
            });
            let mut last = Vec::new();
            for round in 0..200 {
                let dest = dir.0.join("out.log");
                export_logs(&dir.0, &dest, "1", 0).unwrap();
                let text = fs::read_to_string(&dest).unwrap();
                let numbers: Vec<u32> = text
                    .lines()
                    .filter_map(|line| line.strip_prefix("line "))
                    .map(|n| {
                        assert_eq!(n.len(), 8, "a line was cut");
                        n.parse().unwrap()
                    })
                    .collect();
                assert!(!numbers.is_empty());
                let whole = numbers.windows(2).all(|two| two[1] == two[0] + 1);
                if !whole {
                    done.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                assert!(whole, "round {round}: a line is missing or twice");
                last.push(*numbers.last().unwrap());
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(last.first() < last.last(), "nothing was written meanwhile");
        });
    }

    #[test]
    fn an_export_is_named_after_its_day() {
        for (seconds, text) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (1_709_251_199, "2024-02-29T23:59:59Z"),
            (1_709_251_200, "2024-03-01T00:00:00Z"),
            (1_798_761_599, "2026-12-31T23:59:59Z"),
        ] {
            assert_eq!(utc(seconds * 1000), text);
        }
        assert_eq!(export_name(0), "pylon-diagnostics-1970-01-01.log");
    }
}
