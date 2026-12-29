// Lightweight self-re-exec crash supervisor.
//
// Runs BEFORE GPUI, FFmpeg, audio, or graphics drivers are initialized so the parent process stays
// immune to GPU/decoder crashes. Tracks two suspend-aware heartbeats (5 s call thread, 15 s
// interface thread; `heartbeat.rs` is the worker's side) and implements the 3-strike poison-stream
// breaker:
//   crash 1 within 60 s -> restart full (audio + video)
//   crash 2 within 60 s -> restart audio-only (`--no-video`, safe mode)
//   crash 3 within 60 s -> stop and explain why.
// The window that explains it is a whole client, which its user may sign in with and go on using. One
// that has lived longer than those 60 s is supervised like any other worker.
// A worker whose call is over for good is never restarted, however it ends.

use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    crash::{resolve_data_dir, unbiased_now_ms, wall_now_ms},
    exit::{ExitKind, classify_exit_code},
    heartbeat::{HeartbeatSnapshot, WorkerPhase, write_atomic},
    instance::InstanceLock,
    program::{OnThirdFailure, Program},
    token_pipe,
    updater::{
        ApplyOutcome, apply_pending_update, consume_pending_update, format_update_failed_banner,
    },
};

pub use crate::exit::APPLY_UPDATE_EXIT_CODE;

/// Process-wide flag flipped when the supervisor receives a session-teardown signal (`SIGTERM` on
/// Linux) so it skips applying any pending update during logout/shutdown.
static SUPERVISOR_SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Exit status returned by a worker in safe mode to request a fresh normal worker with video on
/// without altering the crash history.
pub const RESTART_NORMAL_EXIT_CODE: u8 = 75;

const SESSION_HEARTBEAT_TIMEOUT_MS: u64 = 5_000;
const WINDOW_HEARTBEAT_TIMEOUT_MS: u64 = 15_000;
const STARTUP_GRACE_MS: u64 = 12_000;
const CRASH_WINDOW_MS: u64 = 60_000;
/// How long the window that explains the crashes has to live to be a client in use.
const IN_USE_AFTER: Duration = Duration::from_millis(CRASH_WINDOW_MS);
const SUSPEND_WALL_JUMP_MS: u64 = 5_000;
const SUSPEND_UNBIASED_MAX_MS: u64 = 2_000;
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// A look at the worker that comes this long after the one before was held up itself.
const LATE_LOOK_MS: u64 = 2_000;

#[derive(Clone, Debug, PartialEq, Eq)]
enum RestartDecision {
    RestartFull,
    RestartAudioOnly { banner: String },
    SayWhy { reason: String },
    Stop { reason: String },
}

/// Pure policy state machine governing the 3-strike poison-stream loop breaker.
#[derive(Debug)]
struct SupervisorPolicy {
    program: Program,
    crash_times_ms: VecDeque<u64>,
}

impl SupervisorPolicy {
    fn new(program: Program) -> Self {
        Self {
            program,
            crash_times_ms: VecDeque::new(),
        }
    }

    /// What follows a worker that died or was killed for `reason`. `call_over` is why its call had
    /// ended for good, if it had: that worker is not brought back.
    fn on_worker_failure(
        &mut self,
        now_unbiased_ms: u64,
        reason: &str,
        call_over: Option<&str>,
    ) -> RestartDecision {
        if let Some(why) = call_over {
            return RestartDecision::Stop {
                reason: format!("Not restarting ({reason}): the call is over ({why})."),
            };
        }
        while let Some(&front) = self.crash_times_ms.front() {
            if now_unbiased_ms.saturating_sub(front) >= CRASH_WINDOW_MS {
                self.crash_times_ms.pop_front();
            } else {
                break;
            }
        }
        self.crash_times_ms.push_back(now_unbiased_ms);
        match self.crash_times_ms.len() {
            1 => RestartDecision::RestartFull,
            2 => RestartDecision::RestartAudioOnly {
                banner: format!(
                    "Recovered in audio-only safe mode after repeated crash ({reason})"
                ),
            },
            _ => {
                let reason = format!(
                    "Stopping after 3 worker failures within 60 s (last: {reason}). Check {}.",
                    self.program.crash_log
                );
                match self.program.on_third_failure {
                    OnThirdFailure::Stop => RestartDecision::Stop { reason },
                    OnThirdFailure::SayWhy => RestartDecision::SayWhy { reason },
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeartbeatVerdict {
    Ok,
    SuspendJumpIgnored,
    SessionHung { age_ms: u64 },
    WindowHung { age_ms: u64 },
}

/// Evaluates the worker's dual heartbeats using suspend-aware clocks plus a wall-clock jump guard.
///
/// Judges by the age of the last beats it has read, never by a read that brought nothing: one
/// failed read is not a hang, and with no snapshot ever read there is nothing to judge.
#[derive(Debug)]
struct HeartbeatMonitor {
    worker_started_unbiased_ms: u64,
    last_check_unbiased_ms: u64,
    last_check_wall_ms: u64,
    grace_until_unbiased_ms: u64,
    last_read: Option<HeartbeatSnapshot>,
}

impl HeartbeatMonitor {
    fn new(now_unbiased_ms: u64, now_wall_ms: u64) -> Self {
        Self {
            worker_started_unbiased_ms: now_unbiased_ms,
            last_check_unbiased_ms: now_unbiased_ms,
            last_check_wall_ms: now_wall_ms,
            grace_until_unbiased_ms: now_unbiased_ms.saturating_add(STARTUP_GRACE_MS),
            last_read: None,
        }
    }

    fn check(
        &mut self,
        now_unbiased_ms: u64,
        now_wall_ms: u64,
        read: Option<HeartbeatSnapshot>,
    ) -> HeartbeatVerdict {
        if read.is_some() {
            self.last_read = read;
        }
        let d_wall = now_wall_ms.saturating_sub(self.last_check_wall_ms);
        let d_unbiased = now_unbiased_ms.saturating_sub(self.last_check_unbiased_ms);
        self.last_check_wall_ms = now_wall_ms;
        self.last_check_unbiased_ms = now_unbiased_ms;

        // System woke from sleep: wall jumped far ahead of unbiased clock -> grant fresh grace.
        if d_wall >= SUSPEND_WALL_JUMP_MS && d_unbiased <= SUSPEND_UNBIASED_MAX_MS {
            self.grant_grace(now_unbiased_ms);
            return HeartbeatVerdict::SuspendJumpIgnored;
        }

        if now_unbiased_ms < self.grace_until_unbiased_ms {
            return HeartbeatVerdict::Ok;
        }

        let Some(last) = &self.last_read else {
            return HeartbeatVerdict::Ok;
        };

        // A call that is over has no thread left to beat, and one not begun has not beaten yet.
        if last.phase != WorkerPhase::Ended && last.session_unbiased_ms > 0 {
            let session_age = now_unbiased_ms.saturating_sub(last.session_unbiased_ms);
            if session_age > SESSION_HEARTBEAT_TIMEOUT_MS {
                return HeartbeatVerdict::SessionHung {
                    age_ms: session_age,
                };
            }
        }
        // An interface thread that has not beaten yet has been silent since the worker started.
        let window_beat = last.window_unbiased_ms.max(self.worker_started_unbiased_ms);
        let window_age = now_unbiased_ms.saturating_sub(window_beat);
        if window_age > WINDOW_HEARTBEAT_TIMEOUT_MS {
            return HeartbeatVerdict::WindowHung { age_ms: window_age };
        }
        HeartbeatVerdict::Ok
    }

    /// Judges nothing for `WINDOW_HEARTBEAT_TIMEOUT_MS` from now.
    fn grant_grace(&mut self, now_unbiased_ms: u64) {
        self.grace_until_unbiased_ms = now_unbiased_ms.saturating_add(WINDOW_HEARTBEAT_TIMEOUT_MS);
    }

    /// Why the worker's call is over for good, once it has said so.
    fn call_over(&self) -> Option<&str> {
        self.last_read
            .as_ref()
            .filter(|last| last.phase == WorkerPhase::Ended)
            .map(|last| last.ended_reason.as_deref().unwrap_or("no reason given"))
    }
}

/// A heartbeat file that takes longer than this to write says nothing about the worker: its own
/// writes wait on the same disk.
const SLOW_WRITE: Duration = Duration::from_secs(1);

/// One supervisor's heartbeat file. The name carries the supervisor's pid and start time, so two
/// viewers on one data directory never share it; it goes when its supervisor does.
struct HeartbeatFile {
    path: PathBuf,
}

impl HeartbeatFile {
    fn new(data_dir: &Path, pid: u32, started_unix_ms: u64) -> Self {
        Self {
            path: data_dir.join(format!("heartbeat-{pid}-{started_unix_ms}.json")),
        }
    }

    /// Whether a heartbeat can reach this file now, tried on a file beside it.
    fn try_writing(&self) -> Result<(), String> {
        let beside = self.path.with_extension("probe");
        let from = Instant::now();
        let written = write_atomic(&beside, "probe.tmp", b"probe");
        let _ = fs::remove_file(&beside);
        written.map_err(|err| format!("{}: {err}", self.path.display()))?;
        if from.elapsed() > SLOW_WRITE {
            return Err(format!(
                "{}: a write took {} ms",
                self.path.display(),
                from.elapsed().as_millis()
            ));
        }
        Ok(())
    }

    fn remove(&self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for HeartbeatFile {
    fn drop(&mut self) {
        self.remove();
        // What a killed worker was in the middle of writing.
        let _ = fs::remove_file(self.path.with_extension("hb.tmp"));
    }
}

/// What stands before a refresh token on the worker's pipe to the supervisor, which keeps the token
/// in its memory. It is never logged, printed, or written to disk.
const TOKEN_PIPE_PREFIX: &str = "\x1ePYLON_SUPERVISOR_TOKEN:";

/// What the supervisor writes into that pipe itself once the worker has ended: everything the worker
/// wrote stands before it. The pipe's own end may never come, where something else holds it open.
const WORKER_ENDED: &str = "\x1ePYLON_SUPERVISOR_WORKER_ENDED\n";

#[derive(Serialize, Deserialize)]
struct StdinTokenInit {
    refresh_token: Option<String>,
}

/// Writes the initial in-memory refresh token (or `None`) to the worker's private stdin pipe.
fn write_initial_refresh_token(mut stdin: impl Write, token: Option<&str>) {
    let payload = StdinTokenInit {
        refresh_token: token.map(str::to_owned),
    };
    if let Ok(line) = serde_json::to_string(&payload) {
        let _ = writeln!(stdin, "{line}");
        let _ = stdin.flush();
    }
}

/// Reads the single-line initial refresh token handshake from the supervisor's private stdin pipe.
fn read_initial_refresh_token(mut reader: impl BufRead) -> Option<String> {
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let parsed: StdinTokenInit = serde_json::from_str(line.trim()).ok()?;
    parsed.refresh_token.filter(|t| !t.is_empty())
}

/// Worker-side entry point reading the supervisor's initial refresh token from stdin. It also takes the
/// pipe that the later ones go back on, so a worker calls it before it starts any other program.
pub fn read_initial_refresh_token_from_stdin() -> Option<String> {
    token_pipe::take();
    let stdin = std::io::stdin();
    read_initial_refresh_token(stdin.lock())
}

/// Formats one private worker->supervisor refresh-token update line.
fn format_refresh_token_line(token: &str) -> String {
    format!("{TOKEN_PIPE_PREFIX}{token}\n")
}

/// Worker-side helper delivering the latest rotated refresh token over the private pipe.
pub fn emit_refresh_token_to_parent(token: &str) {
    if token.is_empty() || token.contains(['\n', '\r']) {
        return;
    }
    token_pipe::tell(&format_refresh_token_line(token));
}

/// Worker-side helper saying that the user signed out: a worker started after this one is given no
/// token.
pub fn emit_signed_out_to_parent() {
    token_pipe::tell(&format_refresh_token_line(""));
}

/// Reads the lines a worker writes to its supervisor, until the worker has ended: captures its
/// refresh tokens into `latest` (RAM only) without forwarding or logging them, while passing any
/// other line through. An empty token is one that a sign-out took back.
///
/// It reads bytes, and looks for a token anywhere in a line: neither a line that is no text nor half a
/// line before a token may lose it or have it printed.
fn pump_worker_stdout(
    mut reader: impl BufRead,
    latest: Arc<Mutex<Option<String>>>,
    mut passthrough: impl Write,
) {
    let prefix = TOKEN_PIPE_PREFIX.as_bytes();
    let mut line = Vec::new();
    loop {
        line.clear();
        if !matches!(reader.read_until(b'\n', &mut line), Ok(1..)) {
            return;
        }
        if place_of(WORKER_ENDED.as_bytes(), &line).is_some() {
            return;
        }
        let Some(at) = place_of(prefix, &line) else {
            let _ = passthrough.write_all(&line);
            let _ = passthrough.flush();
            continue;
        };
        let _ = passthrough.write_all(&line[..at]);
        let _ = passthrough.flush();
        // Without its end it may be cut short.
        let token = line[at + prefix.len()..].strip_suffix(b"\n");
        let token = token.and_then(|token| std::str::from_utf8(token).ok());
        if let Some(token) = token {
            let token = token.trim_end_matches('\r').to_owned();
            *latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(token);
        }
    }
}

fn place_of(what: &[u8], line: &[u8]) -> Option<usize> {
    line.windows(what.len()).position(|part| part == what)
}

/// Runs the supervisor parent loop, re-execing the current executable with `--worker`.
pub fn run_supervisor(
    program: Program,
    raw_args: &[String],
    data_dir_override: Option<&Path>,
) -> ExitCode {
    run_supervisor_with_lock(program, raw_args, data_dir_override, None)
}

/// Runs the supervisor parent loop while owning `lock` so it can be explicitly released right
/// before `exec`ing an updated binary or exiting after spawning an install-on-quit setup.
pub fn run_supervisor_with_lock(
    program: Program,
    raw_args: &[String],
    data_dir_override: Option<&Path>,
    lock: Option<InstanceLock>,
) -> ExitCode {
    install_shutdown_signal_handler();
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(err) => {
            eprintln!("{} supervisor: current_exe failed: {err}", program.name);
            return ExitCode::FAILURE;
        }
    };
    let data_dir = resolve_data_dir(program, data_dir_override);
    if let Some(logs) = data_dir.join(program.crash_log).parent() {
        let _ = fs::create_dir_all(logs);
    }
    let code = supervise_with_options(
        program,
        &data_dir,
        IN_USE_AFTER,
        lock,
        &SUPERVISOR_SHUTDOWN,
        |worker| {
            let mut command = Command::new(&exe);
            command.args(build_worker_args(
                raw_args,
                worker.heartbeat_file,
                worker.state_file,
                worker.audio_only,
                worker.banner,
                worker.after_crashes,
            ));
            command
        },
    );
    ExitCode::from(code)
}

#[cfg(target_os = "linux")]
fn install_shutdown_signal_handler() {
    extern "C" fn on_sigterm(_: libc::c_int) {
        SUPERVISOR_SHUTDOWN.store(true, Ordering::Release);
    }
    SUPERVISOR_SHUTDOWN.store(false, Ordering::Release);
    // SAFETY: an all-zero `sigaction` is valid and `on_sigterm` performs only an atomic store.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_sigterm as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&raw mut action.sa_mask);
        let _ = libc::sigaction(libc::SIGTERM, &raw const action, std::ptr::null_mut());
    }
}

#[cfg(not(target_os = "linux"))]
fn install_shutdown_signal_handler() {
    SUPERVISOR_SHUTDOWN.store(false, Ordering::Release);
}

/// Optional per-run supervisor log file (`logs/client-supervisor.log` for `OnThirdFailure::SayWhy`).
struct SupervisorLog {
    file: Option<fs::File>,
}

impl SupervisorLog {
    fn open(program: Program, data_dir: &Path) -> Self {
        if program.on_third_failure != OnThirdFailure::SayWhy {
            return Self { file: None };
        }
        let path = data_dir.join("logs").join("client-supervisor.log");
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = fs::File::create(path).ok();
        Self { file }
    }

    fn line(&mut self, msg: &str) {
        eprintln!("{msg}");
        if let Some(file) = self.file.as_mut() {
            let _ = writeln!(file, "{msg}");
            let _ = file.flush();
        }
    }
}

/// What the next worker is started with.
struct WorkerStart<'a> {
    heartbeat_file: &'a Path,
    state_file: &'a Path,
    audio_only: bool,
    banner: Option<&'a str>,
    after_crashes: Option<&'a str>,
}

/// Starts workers with `command` and restarts them as the policy says, until one ends the run.
/// Returns the supervisor's exit status.
#[cfg(test)]
fn supervise(
    program: Program,
    data_dir: &Path,
    command: impl Fn(&WorkerStart<'_>) -> Command,
) -> u8 {
    let shutdown = AtomicBool::new(false);
    supervise_with_options(program, data_dir, IN_USE_AFTER, None, &shutdown, command)
}

/// The same, where the window that explains the crashes counts as in use after another time.
#[cfg(all(test, unix))]
fn supervise_with(
    program: Program,
    data_dir: &Path,
    in_use_after: Duration,
    command: impl Fn(&WorkerStart<'_>) -> Command,
) -> u8 {
    let shutdown = AtomicBool::new(false);
    supervise_with_options(program, data_dir, in_use_after, None, &shutdown, command)
}

/// Full supervisor loop with explicit `InstanceLock` ownership and shutdown-signal tracking.
fn supervise_with_options(
    program: Program,
    data_dir: &Path,
    in_use_after: Duration,
    mut lock: Option<InstanceLock>,
    shutdown: &AtomicBool,
    command: impl Fn(&WorkerStart<'_>) -> Command,
) -> u8 {
    let mut log = SupervisorLog::open(program, data_dir);
    let state_file = active_call_path(program, data_dir);
    // Remove any stale active-call file left behind by a previous power cut before spawning the
    // first worker so a later crash never attempts to rejoin an old call.
    let _ = fs::remove_file(&state_file);

    let heartbeat = HeartbeatFile::new(data_dir, std::process::id(), wall_now_ms());
    if let Err(why) = heartbeat.try_writing() {
        say_no_heartbeat(program, &why);
    }

    let mut policy = SupervisorPolicy::new(program);
    let mut audio_only = false;
    let mut banner: Option<String> = None;
    let mut after_crashes: Option<String> = None;
    let mut showing_after_crashes = false;
    // `None` until a worker tells one, and empty once its user signed out.
    let latest_refresh_token: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let code = loop {
        heartbeat.remove();
        let mut cmd = command(&WorkerStart {
            heartbeat_file: &heartbeat.path,
            state_file: &state_file,
            audio_only,
            banner: banner.as_deref(),
            after_crashes: after_crashes.as_deref(),
        });
        let current_token = if showing_after_crashes {
            None
        } else {
            latest_refresh_token
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        };
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let tokens = token_pipe::for_worker(&mut cmd);
        if let Err(err) = &tokens {
            log.line(&format!(
                "{} supervisor: no pipe for the worker's sign-in ({err}): a restart will ask for it",
                program.name
            ));
        }
        // Once the supervisor was told a refresh token, also one that a sign-out took back since (or
        // is showing the crash explanation), spawned workers never inherit `PYLON_PASSWORD`.
        if current_token.is_some() || showing_after_crashes {
            cmd.env_remove(pylon_call_core::args::PASSWORD_VAR);
        }
        #[cfg(target_os = "linux")]
        sanitize_appimage_env(&mut cmd);
        #[cfg(target_os = "windows")]
        cmd.env(
            crate::parent::SUPERVISOR_PID_VAR,
            std::process::id().to_string(),
        );
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                log.line(&format!(
                    "{} supervisor: failed to spawn worker: {err}",
                    program.name
                ));
                break 1;
            }
        };
        // Open until the worker has ended: a worker whose standard input ends knows that its
        // supervisor is gone.
        let mut lifeline = child.stdin.take();
        if let Some(stdin) = &mut lifeline {
            let token = current_token.as_deref().filter(|token| !token.is_empty());
            write_initial_refresh_token(stdin, token);
        }
        let token_pump = tokens.ok().and_then(|(read, write)| {
            let latest = Arc::clone(&latest_refresh_token);
            let pump = std::thread::Builder::new()
                .name("supervisor-token-pipe".into())
                .spawn(move || pump_worker_stdout(BufReader::new(read), latest, std::io::stdout()));
            Some((pump.ok()?, write))
        });

        let mut monitor = HeartbeatMonitor::new(unbiased_now_ms(), wall_now_ms());
        let end = watch_worker(program, &mut child, &mut monitor, &heartbeat, shutdown);
        drop(lifeline);
        if let Some((pump, mut write)) = token_pump {
            // Everything the worker told is taken in before the next one starts.
            let _ = write.write_all(WORKER_ENDED.as_bytes());
            let _ = pump.join();
        }
        let lived = unbiased_now_ms().saturating_sub(monitor.worker_started_unbiased_ms);
        let reason = match end {
            WorkerEnd::Finished(code) => break code,
            WorkerEnd::Shutdown => {
                log.line(&format!(
                    "{} supervisor: shutdown signal received; skipping any pending update",
                    program.name
                ));
                let _ = consume_pending_update(data_dir);
                break 0;
            }
            WorkerEnd::RestartNormal => {
                log.line(&format!(
                    "{} supervisor: worker requested normal restart with video enabled",
                    program.name
                ));
                audio_only = false;
                banner = None;
                after_crashes = None;
                showing_after_crashes = false;
                continue;
            }
            WorkerEnd::ApplyUpdate => {
                if shutdown.load(Ordering::Acquire) {
                    log.line(&format!(
                        "{} supervisor: shutdown in progress; skipping pending update",
                        program.name
                    ));
                    let _ = consume_pending_update(data_dir);
                    break 0;
                }
                match apply_pending_update(data_dir, &mut lock) {
                    ApplyOutcome::NoPendingUpdate => {
                        log.line(&format!(
                            "{} supervisor: worker exited with update code {} but no pending-update.json was found",
                            program.name, APPLY_UPDATE_EXIT_CODE
                        ));
                        break 0;
                    }
                    ApplyOutcome::DoneNoRestart => {
                        log.line(&format!(
                            "{} supervisor: update applied without restart; exiting",
                            program.name
                        ));
                        break 0;
                    }
                    ApplyOutcome::ExecRestart {
                        program: target_exe,
                    } => {
                        log.line(&format!(
                            "{} supervisor: update applied; releasing lock and launching {}",
                            program.name,
                            target_exe.display()
                        ));
                        let _ = fs::remove_file(&state_file);
                        heartbeat.remove();
                        drop(lock.take());
                        match exec_updated_program(&target_exe) {
                            Ok(()) => break 0,
                            Err(err) => {
                                log.line(&format!(
                                    "{} supervisor: failed to exec updated binary {}: {err}",
                                    program.name,
                                    target_exe.display()
                                ));
                                lock = InstanceLock::try_acquire(data_dir).ok();
                                audio_only = false;
                                banner = Some(format_update_failed_banner(&format!(
                                    "Could not launch updated Pylon: {err}"
                                )));
                                after_crashes = None;
                                showing_after_crashes = false;
                                continue;
                            }
                        }
                    }
                    ApplyOutcome::RelaunchOldWithBanner { message } => {
                        log.line(&format!(
                            "{} supervisor: update did not complete ({message}); relaunching previous worker",
                            program.name
                        ));
                        banner = Some(format_update_failed_banner(&message));
                        after_crashes = None;
                        showing_after_crashes = false;
                        continue;
                    }
                }
            }
            WorkerEnd::Failed(reason) => reason,
        };
        if showing_after_crashes && u128::from(lived) < in_use_after.as_millis() {
            log.line(&format!(
                "{} supervisor: final crash-notice worker failed ({reason}); exiting",
                program.name
            ));
            break 1;
        }
        // It was in use, and what it told of its user is worth keeping again.
        showing_after_crashes = false;
        match policy.on_worker_failure(unbiased_now_ms(), &reason, monitor.call_over()) {
            RestartDecision::RestartFull => {
                log.line(&format!(
                    "{} supervisor: {reason}; restarting full worker",
                    program.name
                ));
                audio_only = false;
                banner = Some(format!("Rejoined call after crash ({reason})"));
                after_crashes = None;
            }
            RestartDecision::RestartAudioOnly { banner: msg } => {
                log.line(&format!(
                    "{} supervisor: {reason}; restarting audio-only safe mode",
                    program.name
                ));
                audio_only = true;
                banner = Some(msg);
                after_crashes = None;
            }
            RestartDecision::SayWhy { reason: msg } => {
                log.line(&format!(
                    "{} supervisor: {msg}; launching final notice worker",
                    program.name
                ));
                *latest_refresh_token
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                let _ = fs::remove_file(&state_file);
                audio_only = true;
                banner = None;
                let log_dir = data_dir
                    .join(program.crash_log)
                    .parent()
                    .unwrap_or(data_dir)
                    .display()
                    .to_string();
                after_crashes = Some(format!("{msg} Logs: {log_dir}"));
                showing_after_crashes = true;
            }
            RestartDecision::Stop { reason: msg } => {
                log.line(&format!("{} supervisor: {msg}", program.name));
                break 1;
            }
        }
    };
    let _ = fs::remove_file(&state_file);
    code
}

enum WorkerEnd {
    /// It ended by itself in a way that is no failure: the supervisor's own exit status.
    Finished(u8),
    /// Session teardown / `SIGTERM` received by the supervisor: stop cleanly without applying
    /// updates or restarting.
    Shutdown,
    /// Worker asked for a fresh normal worker with video on (safe-mode "Turn video on").
    RestartNormal,
    /// Worker wrote `pending-update.json` and exited with `APPLY_UPDATE_EXIT_CODE` (76).
    ApplyUpdate,
    /// It died, or was killed as hung, for this reason.
    Failed(String),
}

/// Waits for the worker's end, killing it when it hangs. What it last wrote is read once more
/// after it ended, so the monitor knows whether its call was over.
fn watch_worker(
    program: Program,
    child: &mut Child,
    monitor: &mut HeartbeatMonitor,
    heartbeat: &HeartbeatFile,
    shutdown: &AtomicBool,
) -> WorkerEnd {
    let mut said = false;
    loop {
        if shutdown.load(Ordering::Acquire) {
            forward_shutdown_to_child(child);
            return WorkerEnd::Shutdown;
        }
        let status = child.try_wait();
        let verdict = monitor.check(
            unbiased_now_ms(),
            wall_now_ms(),
            HeartbeatSnapshot::read(&heartbeat.path),
        );
        match status {
            Ok(Some(status)) => match classify_exit_code(status.code()) {
                ExitKind::Clean => return WorkerEnd::Finished(0),
                ExitKind::Usage => return WorkerEnd::Finished(2),
                ExitKind::RestartNormal => return WorkerEnd::RestartNormal,
                ExitKind::ApplyUpdate => return WorkerEnd::ApplyUpdate,
                ExitKind::Crash => {
                    return WorkerEnd::Failed(format!("worker exited with {status}"));
                }
            },
            Ok(None) => {}
            Err(err) => return WorkerEnd::Failed(format!("wait error: {err}")),
        }
        let hung = match verdict {
            HeartbeatVerdict::Ok | HeartbeatVerdict::SuspendJumpIgnored => None,
            HeartbeatVerdict::SessionHung { age_ms } => {
                Some(format!("session heartbeat timed out after {age_ms} ms"))
            }
            HeartbeatVerdict::WindowHung { age_ms } => {
                Some(format!("window heartbeat timed out after {age_ms} ms"))
            }
        };
        if let Some(reason) = hung {
            // Old beats from a disk that takes no new ones say nothing about the worker.
            if let Err(why) = heartbeat.try_writing() {
                if !std::mem::replace(&mut said, true) {
                    say_no_heartbeat(program, &why);
                }
                monitor.grant_grace(unbiased_now_ms());
            } else {
                let _ = child.kill();
                let _ = child.wait();
                return WorkerEnd::Failed(reason);
            }
        }
        let looked = unbiased_now_ms();
        std::thread::sleep(LOOK_EVERY);
        // Beats that grew old while this process stood still itself say nothing about the worker:
        // both processes were stopped together.
        let now = unbiased_now_ms();
        if now.saturating_sub(looked) > LATE_LOOK_MS {
            monitor.grant_grace(now);
        }
    }
}

fn say_no_heartbeat(program: Program, why: &str) {
    eprintln!(
        "{} supervisor: no heartbeat can be written ({why}); a hang will not be \
         noticed, only the worker's exit",
        program.name
    );
}

fn build_worker_args(
    raw_args: &[String],
    hb_file: &Path,
    state_file: &Path,
    audio_only: bool,
    banner: Option<&str>,
    after_crashes: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::with_capacity(raw_args.len() + 10);
    out.push("--worker".into());
    let mut skip_next = false;
    for arg in raw_args {
        if skip_next {
            skip_next = false;
            continue;
        }
        match arg.as_str() {
            "--supervisor" | "--worker" | "--no-supervisor" | "--already-running" => continue,
            "--heartbeat-file" | "--state-file" | "--banner" | "--after-crashes" => {
                skip_next = true;
                continue;
            }
            _ => out.push(arg.clone()),
        }
    }
    out.push("--heartbeat-file".into());
    out.push(hb_file.to_string_lossy().into_owned());
    out.push("--state-file".into());
    out.push(state_file.to_string_lossy().into_owned());
    if audio_only && !out.iter().any(|a| a == "--no-video") {
        out.push("--no-video".into());
    }
    if let Some(b) = banner {
        out.push("--banner".into());
        out.push(b.to_string());
    }
    if let Some(reason) = after_crashes {
        out.push("--after-crashes".into());
        out.push(reason.to_string());
    }
    out
}

/// Where the call that is on is noted when no path is given.
pub fn active_call_path(program: Program, data_dir: &Path) -> PathBuf {
    data_dir.join(program.state_file)
}

#[cfg(any(target_os = "linux", test))]
const APPIMAGE_SANITIZED_VARS: &[&str] = &[
    "LD_LIBRARY_PATH",
    "PATH",
    "XDG_DATA_DIRS",
    "GSETTINGS_SCHEMA_DIR",
];

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum EnvUpdate {
    Unchanged,
    Set(String),
    Remove,
}

/// Strips colon-separated entries inside `appdir` (exact match or `<appdir>/...`) from a
/// search-path variable injected by an AppImage launcher.
///
/// Returns `EnvUpdate::Remove` when stripping leaves no non-empty entries so the caller removes
/// the variable rather than setting it to `""` (empty `LD_LIBRARY_PATH` or `PATH` adds `.` on
/// Linux).
#[cfg(any(target_os = "linux", test))]
fn strip_appdir_entries(value: &str, appdir: &str) -> EnvUpdate {
    let normalized = appdir.trim_end_matches('/');
    if normalized.is_empty() {
        return EnvUpdate::Unchanged;
    }
    let mut stripped_any = false;
    let mut kept = Vec::new();
    for entry in value.split(':') {
        let under_appdir = entry == normalized
            || entry
                .strip_prefix(normalized)
                .is_some_and(|rest| rest.starts_with('/'));
        if under_appdir {
            stripped_any = true;
        } else if !entry.is_empty() {
            kept.push(entry);
        }
    }
    if !stripped_any {
        return EnvUpdate::Unchanged;
    }
    if kept.is_empty() {
        EnvUpdate::Remove
    } else {
        EnvUpdate::Set(kept.join(":"))
    }
}

#[cfg(any(target_os = "linux", test))]
fn apply_appimage_env_sanitization<F>(cmd: &mut Command, appdir: Option<&str>, lookup: F)
where
    F: Fn(&str) -> Option<String>,
{
    let Some(appdir) = appdir.filter(|dir| !dir.trim_end_matches('/').is_empty()) else {
        return;
    };
    for &var in APPIMAGE_SANITIZED_VARS {
        let Some(value) = lookup(var) else {
            continue;
        };
        match strip_appdir_entries(&value, appdir) {
            EnvUpdate::Unchanged => {}
            EnvUpdate::Set(cleaned) => {
                cmd.env(var, cleaned);
            }
            EnvUpdate::Remove => {
                cmd.env_remove(var);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn sanitize_appimage_env(cmd: &mut Command) {
    let appdir = std::env::var("APPDIR").ok();
    apply_appimage_env_sanitization(cmd, appdir.as_deref(), |var| std::env::var(var).ok());
}

fn forward_shutdown_to_child(child: &mut Child) {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `child.id()` is a live child process PID owned by this supervisor.
        unsafe {
            let _ = libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Replaces the current supervisor process with the updated executable using clean arguments and a
/// sanitized environment (stripping stale AppImage paths so the new binary starts fresh).
fn exec_updated_program(program: &Path) -> std::io::Result<()> {
    let mut cmd = Command::new(program);
    #[cfg(target_os = "linux")]
    {
        sanitize_appimage_env(&mut cmd);
        cmd.env_remove("APPIMAGE");
        cmd.env_remove("APPDIR");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec())
    }
    #[cfg(not(unix))]
    {
        let _ = cmd.spawn()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, thread::JoinHandle};

    use super::*;
    #[cfg(target_os = "linux")]
    use crate::notifications::private_bus::end_with_this_thread;
    use crate::{
        exit::{Asked, Ends, Exit},
        heartbeat::{HeartbeatWriter, WorkerPulse},
    };

    #[test]
    fn poison_stream_breaker_restarts_full_then_audio_only_then_stops() {
        let mut p = SupervisorPolicy::new(Program::VIEWER);
        assert_eq!(
            p.on_worker_failure(1_000, "segfault", None),
            RestartDecision::RestartFull
        );
        assert!(matches!(
            p.on_worker_failure(15_000, "segfault", None),
            RestartDecision::RestartAudioOnly { .. }
        ));
        assert!(matches!(
            p.on_worker_failure(30_000, "segfault", None),
            RestartDecision::Stop { .. }
        ));
    }

    #[test]
    fn poison_stream_window_resets_after_sixty_seconds() {
        let mut p = SupervisorPolicy::new(Program::VIEWER);
        assert_eq!(
            p.on_worker_failure(1_000, "a", None),
            RestartDecision::RestartFull
        );
        assert!(matches!(
            p.on_worker_failure(10_000, "b", None),
            RestartDecision::RestartAudioOnly { .. }
        ));
        // 65 s after the second crash, both earlier crashes expired.
        assert_eq!(
            p.on_worker_failure(75_000, "c", None),
            RestartDecision::RestartFull
        );
    }

    fn beats(session: u64, window: u64, wall: u64) -> Option<HeartbeatSnapshot> {
        let pulse = WorkerPulse::new();
        pulse.call_started(session);
        pulse.beat_window(window);
        Some(pulse.snapshot(wall))
    }

    #[test]
    fn dual_heartbeat_distinguishes_session_window_and_system_suspend() {
        let mut mon = HeartbeatMonitor::new(10_000, 1_000_000);
        // Inside startup grace: OK even without heartbeat file.
        assert_eq!(mon.check(15_000, 1_005_000, None), HeartbeatVerdict::Ok);

        // Fresh heartbeats past grace: OK.
        let fresh = beats(24_000, 24_000, 1_014_000);
        assert_eq!(
            mon.check(25_000, 1_015_000, fresh.clone()),
            HeartbeatVerdict::Ok
        );

        // System suspends for 120 s of wall time while unbiased clock advances only 100 ms.
        assert_eq!(
            mon.check(25_100, 1_135_000, fresh.clone()),
            HeartbeatVerdict::SuspendJumpIgnored
        );
        // Immediate tick after wake stays inside post-suspend grace.
        assert_eq!(
            mon.check(26_000, 1_135_900, fresh.clone()),
            HeartbeatVerdict::Ok
        );

        // Now after post-suspend grace expires: session stale (> 5 s) trips while window is fresh.
        let session_stale = beats(35_000, 41_000, 1_151_000);
        assert!(matches!(
            mon.check(42_000, 1_152_000, session_stale),
            HeartbeatVerdict::SessionHung { .. }
        ));

        // Window stale (> 15 s) trips even when session is healthy.
        let window_stale = beats(59_000, 42_000, 1_169_000);
        assert!(matches!(
            mon.check(60_000, 1_170_000, window_stale),
            HeartbeatVerdict::WindowHung { .. }
        ));
    }

    #[test]
    fn private_pipe_hands_off_and_updates_refresh_tokens_without_leaking_to_stdout() {
        // Parent -> Worker stdin handshake.
        let mut pipe_in = Vec::new();
        write_initial_refresh_token(&mut pipe_in, Some("rt-secret-1"));
        assert_eq!(
            read_initial_refresh_token(pipe_in.as_slice()),
            Some("rt-secret-1".into())
        );

        let mut empty_in = Vec::new();
        write_initial_refresh_token(&mut empty_in, None);
        assert_eq!(read_initial_refresh_token(empty_in.as_slice()), None);

        // Worker -> Parent stdout pump captures rotated tokens into RAM and strips them from stdout.
        let mut worker_out = String::new();
        worker_out.push_str("ordinary line 1\n");
        worker_out.push_str(&format_refresh_token_line("rt-secret-2"));
        worker_out.push_str("ordinary line 2\n");
        worker_out.push_str(&format_refresh_token_line("rt-secret-3"));

        let latest = Arc::new(Mutex::new(None));
        let mut passthrough = Vec::new();
        pump_worker_stdout(worker_out.as_bytes(), Arc::clone(&latest), &mut passthrough);
        assert_eq!(*latest.lock().unwrap(), Some("rt-secret-3".into()));
        let forwarded = String::from_utf8(passthrough).unwrap();
        assert_eq!(forwarded, "ordinary line 1\nordinary line 2\n");
        assert!(!forwarded.contains("rt-secret"));
    }

    #[test]
    fn crash_rejoin_uses_rotated_refresh_token_from_pipe_without_password_or_reuse() {
        use std::io::{Read, Write as IoWrite};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Single-use refresh-token mock backend: login -> rt-1; refresh(rt-1) -> rt-2;
        // refresh(rt-2) -> rt-3. Reusing any prior token returns 401 refresh_reused.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let expected_rt = Arc::new(Mutex::new(String::from("rt-1")));
        let reuse_errors = Arc::new(AtomicUsize::new(0));
        let exp_c = Arc::clone(&expected_rt);
        let reuse_c = Arc::clone(&reuse_errors);

        let server_thread = std::thread::spawn(move || {
            for req_idx in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let body = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                let now = wall_now_ms();
                let (status, resp_json) = if req_str.starts_with("POST /auth/login ") {
                    (
                        "200 OK",
                        serde_json::json!({
                            "access_token": "at-1",
                            "access_expires_at": now + 900_000,
                            "refresh_token": "rt-1",
                            "refresh_expires_at": now + 86_400_000,
                            "server_time": now,
                            "client": { "id": "42", "name": "alice" }
                        }),
                    )
                } else {
                    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                    let got = parsed["refresh_token"].as_str().unwrap_or("");
                    let mut exp = exp_c.lock().unwrap();
                    if got != *exp {
                        reuse_c.fetch_add(1, Ordering::SeqCst);
                        (
                            "401 Unauthorized",
                            serde_json::json!({ "code": "refresh_reused", "message": "reused" }),
                        )
                    } else {
                        let next_num = req_idx + 1;
                        let next_rt = format!("rt-{next_num}");
                        *exp = next_rt.clone();
                        (
                            "200 OK",
                            serde_json::json!({
                                "access_token": format!("at-{next_num}"),
                                "access_expires_at": now + 900_000,
                                "refresh_token": next_rt,
                                "refresh_expires_at": now + 86_400_000,
                                "server_time": now,
                                "client": { "id": "42", "name": "alice" }
                            }),
                        )
                    }
                };
                let body_str = resp_json.to_string();
                let raw = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = stream.write_all(raw.as_bytes());
            }
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let base_url = format!("http://{addr}");
        let supervisor_ram: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        // Worker #1: logs in with password, rotates rt-1 -> rt-2, writes both updates to pipe.
        let mut w1_stdout = Vec::<u8>::new();
        rt.block_on(async {
            let timing = pylon_call_core::AuthTiming {
                request_timeout: Duration::from_secs(5),
                ..pylon_call_core::AuthTiming::default()
            };
            let s1 = pylon_call_core::AccountSession::login_at_base(
                &pylon_call_core::auth::default_tls_config(),
                base_url.clone(),
                "alice",
                "pw",
                "test",
                timing,
            )
            .await
            .unwrap();
            let pipe_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
            let pb = Arc::clone(&pipe_buf);
            s1.set_refresh_token_sink(Arc::new(move |tok| {
                pb.lock()
                    .unwrap()
                    .extend_from_slice(format_refresh_token_line(&tok).as_bytes());
            }));
            s1.refresh().await.unwrap();
            w1_stdout = pipe_buf.lock().unwrap().clone();
        });
        // Supervisor consumes worker #1's stdout pipe before worker #2 restarts.
        let mut passthrough = Vec::new();
        pump_worker_stdout(
            w1_stdout.as_slice(),
            Arc::clone(&supervisor_ram),
            &mut passthrough,
        );
        assert!(passthrough.is_empty());
        assert_eq!(*supervisor_ram.lock().unwrap(), Some("rt-2".into()));

        // Worker #1 crashes -> supervisor writes rt-2 to worker #2 stdin (no password!).
        let mut w2_stdin = Vec::new();
        write_initial_refresh_token(&mut w2_stdin, supervisor_ram.lock().unwrap().as_deref());
        let handed_token = read_initial_refresh_token(w2_stdin.as_slice()).unwrap();
        assert_eq!(handed_token, "rt-2");

        // Worker #2 authenticates purely from handed_token -> rotates rt-2 -> rt-3.
        let mut w2_stdout = Vec::<u8>::new();
        rt.block_on(async {
            let s2 = pylon_call_core::AccountSession::from_refresh_token_at_base(
                &pylon_call_core::auth::default_tls_config(),
                base_url,
                handed_token,
                pylon_call_core::AuthTiming::default(),
            )
            .await
            .unwrap();
            assert_eq!(s2.client().unwrap().id.as_str(), "42");
            let pipe_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
            let pb = Arc::clone(&pipe_buf);
            s2.set_refresh_token_sink(Arc::new(move |tok| {
                pb.lock()
                    .unwrap()
                    .extend_from_slice(format_refresh_token_line(&tok).as_bytes());
            }));
            w2_stdout = pipe_buf.lock().unwrap().clone();
        });
        pump_worker_stdout(
            w2_stdout.as_slice(),
            Arc::clone(&supervisor_ram),
            &mut passthrough,
        );
        assert_eq!(*supervisor_ram.lock().unwrap(), Some("rt-3".into()));
        assert_eq!(reuse_errors.load(Ordering::SeqCst), 0);
        server_thread.join().unwrap();
    }

    /// What a worker's call thread does at one moment.
    #[derive(Clone, Copy, PartialEq)]
    enum Call {
        /// Running, whether or not any media flows.
        Alive,
        /// Something holds the thread.
        Held,
        /// Returned, for this reason.
        Over(&'static str),
    }

    /// Runs the real pulse, monitor and heartbeat timings against a clock of our own: the call
    /// thread as `call` says, the interface thread's timer while `interface` holds, the writer
    /// every second, and the supervisor every 250 ms, whose read succeeds while `readable` holds.
    /// Returns when the first verdict other than `Ok` fell, with the monitor.
    fn run_worker(
        call: impl Fn(u64) -> Call,
        interface: impl Fn(u64) -> bool,
        readable: impl Fn(u64) -> bool,
    ) -> (Option<(u64, HeartbeatVerdict)>, HeartbeatMonitor) {
        const START: u64 = 1_000_000;
        const WALL: u64 = 5_000_000;
        let pulse = WorkerPulse::new();
        let mut monitor = HeartbeatMonitor::new(START, WALL);
        let mut file = None;
        for t in (0..120_000u64).step_by(50) {
            if t % 1_000 == 600 {
                match call(t) {
                    Call::Alive if t == 600 => pulse.call_started(START + t),
                    Call::Alive => pulse.beat_session(START + t),
                    Call::Held => {}
                    Call::Over(why) => pulse.ended(why),
                }
            }
            if t % 1_000 == 300 && interface(t) {
                pulse.beat_window(START + t);
            }
            if t % 1_000 == 0 {
                file = Some(pulse.snapshot(WALL + t));
            }
            if t % 250 == 0 {
                let read = file.clone().filter(|_| readable(t));
                let verdict = monitor.check(START + t, WALL + t, read);
                if verdict != HeartbeatVerdict::Ok {
                    return (Some((t, verdict)), monitor);
                }
            }
        }
        (None, monitor)
    }

    fn always(_: u64) -> bool {
        true
    }

    #[test]
    fn a_live_call_thread_and_interface_thread_are_left_alone_for_120_s() {
        // Beats are all there is to it: slow first media, a session torn down, a reconnect and a
        // hidden window leave both threads beating and are this same case.
        assert_eq!(run_worker(|_| Call::Alive, always, always).0, None);
    }

    #[test]
    fn a_call_that_ended_for_good_is_neither_a_hang_nor_restarted() {
        for (ends_at, why) in [
            (60_000, "voice ended: kicked"),
            (1_000, "login refused: wrong password"),
        ] {
            let call = |t| {
                if t < ends_at {
                    Call::Alive
                } else {
                    Call::Over(why)
                }
            };
            let (hang, monitor) = run_worker(call, always, always);
            assert_eq!(hang, None, "{why}");
            let decision = SupervisorPolicy::new(Program::VIEWER).on_worker_failure(
                0,
                "worker exited with 101",
                monitor.call_over(),
            );
            let RestartDecision::Stop { reason } = decision else {
                panic!("{why}: {decision:?}");
            };
            assert!(reason.contains(why), "{reason}");
        }
    }

    #[test]
    fn an_interface_that_hangs_after_the_call_ended_is_a_hang_that_is_not_restarted() {
        let call = |t| {
            if t < 20_000 {
                Call::Alive
            } else {
                Call::Over("kicked")
            }
        };
        let (hang, monitor) = run_worker(call, |t| t < 60_000, always);
        assert!(
            matches!(hang, Some((_, HeartbeatVerdict::WindowHung { .. }))),
            "{hang:?}"
        );
        assert!(matches!(
            SupervisorPolicy::new(Program::VIEWER).on_worker_failure(
                0,
                "hung",
                monitor.call_over()
            ),
            RestartDecision::Stop { .. }
        ));
    }

    #[test]
    fn a_call_thread_held_for_6_s_is_reported_session_hung() {
        let held = |t| {
            if (60_000..66_000).contains(&t) {
                Call::Held
            } else {
                Call::Alive
            }
        };
        let (hang, monitor) = run_worker(held, always, always);
        let Some((at, HeartbeatVerdict::SessionHung { age_ms })) = hang else {
            panic!("{hang:?}");
        };
        assert!((64_000..=66_500).contains(&at), "at {at} ms");
        assert!(age_ms > SESSION_HEARTBEAT_TIMEOUT_MS);
        assert_eq!(monitor.call_over(), None);
    }

    #[test]
    fn an_interface_thread_blocked_for_16_s_is_reported_window_hung_and_for_6_s_is_not() {
        let blocked = |t: u64| !(60_000..76_000).contains(&t);
        let (hang, _) = run_worker(|_| Call::Alive, blocked, always);
        let Some((at, HeartbeatVerdict::WindowHung { age_ms })) = hang else {
            panic!("{hang:?}");
        };
        assert!((74_000..=76_500).contains(&at), "at {at} ms");
        assert!(age_ms > WINDOW_HEARTBEAT_TIMEOUT_MS);

        let stalled = |t: u64| !(60_000..66_500).contains(&t);
        assert_eq!(run_worker(|_| Call::Alive, stalled, always).0, None);
    }

    #[test]
    fn an_interface_thread_that_never_beats_is_window_hung_after_its_timeout() {
        let (hang, _) = run_worker(|_| Call::Alive, |_| false, always);
        let Some((at, HeartbeatVerdict::WindowHung { .. })) = hang else {
            panic!("{hang:?}");
        };
        assert!(
            at > WINDOW_HEARTBEAT_TIMEOUT_MS && at < 16_000,
            "at {at} ms"
        );
    }

    #[test]
    fn a_read_that_brings_nothing_is_judged_by_the_last_beats_read() {
        // One missed read, and one that never works at all: neither is a hang.
        assert_eq!(run_worker(|_| Call::Alive, always, |t| t != 60_000).0, None);
        assert_eq!(run_worker(|_| Call::Alive, always, |_| false).0, None);
        // Reads that go on failing leave the beats to grow old: the session's timeout counts.
        let (hang, _) = run_worker(|_| Call::Alive, always, |t| t < 60_000);
        let Some((at, HeartbeatVerdict::SessionHung { .. })) = hang else {
            panic!("{hang:?}");
        };
        assert!((63_000..66_000).contains(&at), "at {at} ms");
    }

    /// A folder of this test's own, gone when it is dropped.
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pylon-sup-{}-{name}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_second_supervisor_on_the_data_directory_leaves_the_firsts_heartbeat_alone() {
        let dir = TestDir::new("two");
        let first = HeartbeatFile::new(&dir.0, 10, 1_000);
        let written = WorkerPulse::new().snapshot(1);
        written.write_atomic(&first.path).unwrap();
        for second in [
            HeartbeatFile::new(&dir.0, 11, 1_000),
            HeartbeatFile::new(&dir.0, 10, 2_000),
        ] {
            second.try_writing().unwrap();
            second.remove();
            WorkerPulse::new()
                .snapshot(2)
                .write_atomic(&second.path)
                .unwrap();
            drop(second);
        }
        assert_eq!(HeartbeatSnapshot::read(&first.path), Some(written));
        assert_eq!(dir.names(), ["heartbeat-10-1000.json"]);
        drop(first);
        assert!(dir.names().is_empty(), "{:?}", dir.names());
    }

    #[test]
    fn a_data_directory_that_takes_no_file_is_found_by_trying() {
        let dir = TestDir::new("unwritable");
        // A plain file where the directory should be, which refuses every user alike.
        let blocked = dir.0.join("data");
        fs::write(&blocked, b"").unwrap();
        let heartbeat = HeartbeatFile::new(&blocked, 1, 1);
        assert!(heartbeat.try_writing().is_err());
    }

    const STAND_IN: &str = "PYLON_TEST_STAND_IN_WORKER";
    const STAND_IN_DIR: &str = "PYLON_TEST_STAND_IN_DIR";

    /// Not a test of its own: the worker process the tests below have `supervise` start. It
    /// passes at once in an ordinary run.
    #[test]
    fn stand_in_worker_process() {
        let (Ok(does), Ok(dir)) = (std::env::var(STAND_IN), std::env::var(STAND_IN_DIR)) else {
            return;
        };
        let (does, heartbeat) = does.split_once('|').unwrap();
        let starts = Path::new(&dir).join("starts");
        let before = fs::read_to_string(&starts).unwrap_or_default();
        fs::write(&starts, format!("{before}{does}\n")).unwrap();
        let pulse = WorkerPulse::new();
        pulse.call_started(unbiased_now_ms());
        if let Some(sign) = does.strip_prefix("calls-until-") {
            call_until_the_supervisor_goes(sign, &pulse, Path::new(&dir));
        }
        if does == "healthy" {
            // A call thread and an interface thread that beat every second, as in a call.
            let _writer =
                HeartbeatWriter::start(Program::VIEWER, Arc::clone(&pulse), heartbeat.into())
                    .unwrap();
            for _ in 0..30 {
                pulse.beat_session(unbiased_now_ms());
                pulse.beat_window(unbiased_now_ms());
                std::thread::sleep(Duration::from_secs(1));
            }
            std::process::exit(0);
        }
        if does == "refused" {
            pulse.ended("login refused: wrong password");
        }
        if does == "tells-tokens" {
            let given = read_initial_refresh_token_from_stdin();
            let tokens = Path::new(&dir).join("tokens");
            let noted = fs::read_to_string(&tokens).unwrap_or_default();
            let given = given.unwrap_or("none".into());
            fs::write(&tokens, format!("{noted}{given}\n")).unwrap();
            #[cfg(target_os = "linux")]
            if noted.is_empty() {
                let look =
                    "test -e /proc/self/fd/$PYLON_SUPERVISOR_TOKEN_PIPE && echo yes || echo no";
                let inherited = Command::new("sh").args(["-c", look]).output().unwrap();
                fs::write(Path::new(&dir).join("inherited"), inherited.stdout).unwrap();
            }
            match noted.lines().count() {
                0 => emit_refresh_token_to_parent("made-up"),
                1 => emit_signed_out_to_parent(),
                _ => std::process::exit(0),
            }
            std::process::exit(7);
        }
        if does == "restart-75-then-finish" {
            let count = before.lines().count() + 1;
            let exit_code = match count {
                // Two crashes put the supervisor in audio-only safe mode.
                1 | 2 => 3,
                // Safe-mode worker requests a normal video-on restart without changing crash count.
                3 => i32::from(RESTART_NORMAL_EXIT_CODE),
                // Next crash is still the 3rd within 60 s -> triggers SayWhy.
                4 => 3,
                // Final after-crashes worker closes cleanly.
                _ => 0,
            };
            HeartbeatWriter::start(Program::CLIENT, pulse, heartbeat.into())
                .unwrap()
                .finish(Duration::from_secs(5));
            std::process::exit(exit_code);
        }
        if does == "say-why-fails-too" {
            HeartbeatWriter::start(Program::CLIENT, pulse, heartbeat.into())
                .unwrap()
                .finish(Duration::from_secs(5));
            std::process::exit(3);
        }
        if does == "check-no-state-file" {
            let state_exists = Path::new(&dir).join(Program::CLIENT.state_file).exists();
            fs::write(
                Path::new(&dir).join("saw-state-file"),
                if state_exists { "yes" } else { "no" },
            )
            .unwrap();
            HeartbeatWriter::start(Program::CLIENT, pulse, heartbeat.into())
                .unwrap()
                .finish(Duration::from_secs(5));
            std::process::exit(0);
        }
        HeartbeatWriter::start(Program::VIEWER, pulse, heartbeat.into())
            .unwrap()
            .finish(Duration::from_secs(5));
        std::process::exit(if does == "finishes" { 0 } else { 3 });
    }

    #[test]
    fn third_failure_with_say_why_launches_final_notice_worker_and_drops_prior_after_crashes_arg() {
        let mut policy = SupervisorPolicy::new(Program::CLIENT);
        assert_eq!(
            policy.on_worker_failure(1_000, "crash-1", None),
            RestartDecision::RestartFull
        );
        assert!(matches!(
            policy.on_worker_failure(2_000, "crash-2", None),
            RestartDecision::RestartAudioOnly { .. }
        ));
        assert!(matches!(
            policy.on_worker_failure(3_000, "crash-3", None),
            RestartDecision::SayWhy { .. }
        ));

        let args = build_worker_args(
            &[
                "--after-crashes".into(),
                "stale reason".into(),
                "--server".into(),
                "example.com".into(),
            ],
            Path::new("/tmp/hb.json"),
            Path::new("/tmp/state.json"),
            true,
            None,
            Some("fresh reason"),
        );
        assert!(!args.iter().any(|a| a == "stale reason"), "{args:?}");
        let after_count = args
            .iter()
            .filter(|a| a.as_str() == "--after-crashes")
            .count();
        assert_eq!(after_count, 1, "{args:?}");
        assert!(args.iter().any(|a| a == "fresh reason"), "{args:?}");

        // If the final notice worker also fails, the supervisor exits with 1 after 4 starts.
        let dir = TestDir::new("say-why-fails");
        let observed = Arc::new(Mutex::new(Vec::<(bool, bool)>::new()));
        let obs = Arc::clone(&observed);
        let code = supervise(Program::CLIENT, &dir.0, |worker| {
            obs.lock()
                .unwrap()
                .push((worker.audio_only, worker.after_crashes.is_some()));
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "supervisor::tests::stand_in_worker_process"])
                .env(
                    STAND_IN,
                    format!("say-why-fails-too|{}", worker.heartbeat_file.display()),
                )
                .env(STAND_IN_DIR, &dir.0);
            command
        });
        assert_eq!(code, 1);
        assert_eq!(
            *observed.lock().unwrap(),
            vec![
                (false, false), // initial worker (crash 1)
                (false, false), // restart full (crash 2)
                (true, false),  // safe mode (crash 3)
                (true, true),   // final --after-crashes worker (fails too -> exit)
            ]
        );
    }

    #[test]
    fn exit_status_75_restarts_normal_worker_without_changing_crash_history() {
        let dir = TestDir::new("exit-75");
        let observed = Arc::new(Mutex::new(Vec::<(bool, bool)>::new()));
        let obs = Arc::clone(&observed);
        let code = supervise(Program::CLIENT, &dir.0, |worker| {
            obs.lock()
                .unwrap()
                .push((worker.audio_only, worker.after_crashes.is_some()));
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "supervisor::tests::stand_in_worker_process"])
                .env(
                    STAND_IN,
                    format!("restart-75-then-finish|{}", worker.heartbeat_file.display()),
                )
                .env(STAND_IN_DIR, &dir.0);
            command
        });
        assert_eq!(code, 0);
        assert_eq!(
            *observed.lock().unwrap(),
            vec![
                (false, false), // start 1 -> crash 1
                (false, false), // start 2 -> crash 2
                (true, false),  // start 3 (safe mode) -> exits 75
                (false, false), // start 4 (fresh normal worker with video on) -> crash 3
                (true, true),   // start 5 (final --after-crashes worker) -> exits 0
            ]
        );
    }

    #[test]
    fn supervisor_removes_leftover_state_file_before_spawning_first_worker() {
        let dir = TestDir::new("leftover-state");
        let stale = dir.0.join(Program::CLIENT.state_file);
        fs::write(&stale, b"{\"stale\":true}").unwrap();
        assert!(stale.exists());

        let code = supervise(Program::CLIENT, &dir.0, |worker| {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "supervisor::tests::stand_in_worker_process"])
                .env(
                    STAND_IN,
                    format!("check-no-state-file|{}", worker.heartbeat_file.display()),
                )
                .env(STAND_IN_DIR, &dir.0);
            command
        });
        assert_eq!(code, 0);
        assert_eq!(
            fs::read_to_string(dir.0.join("saw-state-file")).unwrap(),
            "no"
        );
        assert!(!stale.exists());
    }

    /// Supervises stand-in workers that do `does`: the exit status and how many were started.
    fn supervise_stand_ins(dir: &TestDir, does: &str) -> (u8, usize) {
        let code = supervise(Program::VIEWER, &dir.0, |worker| {
            let mut command = Command::new(std::env::current_exe().unwrap());
            // Those in a call are there to notice the end of their supervisor by themselves.
            #[cfg(target_os = "linux")]
            if !does.starts_with("calls-until-") {
                end_with_this_thread(&mut command);
            }
            command
                .args(["--exact", "supervisor::tests::stand_in_worker_process"])
                .env(
                    STAND_IN,
                    format!("{does}|{}", worker.heartbeat_file.display()),
                )
                .env(STAND_IN_DIR, &dir.0);
            command
        });
        let starts = fs::read_to_string(dir.0.join("starts")).unwrap();
        (code, starts.lines().count())
    }

    /// What a worker leaves running, and how it ends itself.
    #[cfg(target_os = "linux")]
    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    /// A browser that was started for a link has the worker's standard output, and here every other
    /// descriptor too, and may run for hours.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_left_running_by_a_worker_does_not_keep_the_supervisor_waiting() {
        let dir = TestDir::new("left-running");
        let began = Instant::now();
        let code = supervise(Program::CLIENT, &dir.0, |_| sh("sleep 4 & exit 0"));
        let took = began.elapsed();
        assert_eq!(code, 0);
        assert!(took < Duration::from_secs(2), "it waited {took:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_left_running_by_a_worker_that_crashed_does_not_hold_up_the_next_one() {
        let dir = TestDir::new("left-running-crash");
        let starts = Mutex::new(Vec::new());
        let began = Instant::now();
        supervise(Program::CLIENT, &dir.0, |_| {
            let mut starts = starts.lock().unwrap();
            starts.push(began.elapsed());
            if starts.len() == 1 {
                sh("sleep 4 & exit 7")
            } else {
                sh("exit 0")
            }
        });
        let second = starts.lock().unwrap()[1];
        assert!(
            second < Duration::from_secs(2),
            "it started after {second:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_window_that_explains_the_crashes_is_supervised_once_it_was_in_use() {
        let dir = TestDir::new("in-use");
        let starts = Mutex::new(Vec::new());
        let in_use_after = Duration::from_millis(500);
        let code = supervise_with(Program::CLIENT, &dir.0, in_use_after, |worker| {
            let mut starts = starts.lock().unwrap();
            starts.push(worker.after_crashes.is_some());
            match starts.len() {
                1..=3 => sh("exit 7"),
                // Its user signs in there and uses it, and then it crashes.
                4 => sh("sleep 1; exit 7"),
                _ => sh("exit 0"),
            }
        });
        let starts = starts.into_inner().unwrap();
        assert_eq!(starts.len(), 5, "the one in use was not replaced");
        assert!(starts[3], "the fourth explains the crashes");
        assert_eq!(code, 0);
    }

    #[test]
    fn a_token_is_taken_in_after_a_line_that_is_no_text() {
        let mut out = b"driver: \xe4rger\n".to_vec();
        out.extend_from_slice(format_refresh_token_line("rt-new").as_bytes());
        let latest = Arc::new(Mutex::new(None));
        pump_worker_stdout(out.as_slice(), Arc::clone(&latest), std::io::sink());
        assert_eq!(*latest.lock().unwrap(), Some("rt-new".to_string()));
    }

    #[test]
    fn a_token_after_half_a_line_is_taken_in_and_not_printed() {
        let mut out = b"Loading... ".to_vec();
        out.extend_from_slice(format_refresh_token_line("rt-secret").as_bytes());
        let latest = Arc::new(Mutex::new(None));
        let mut passed = Vec::new();
        pump_worker_stdout(out.as_slice(), Arc::clone(&latest), &mut passed);
        assert_eq!(passed, b"Loading... ");
        assert_eq!(*latest.lock().unwrap(), Some("rt-secret".to_string()));
    }

    /// A worker that is killed can leave a token cut short, and the supervisor's own mark right behind
    /// it. Nothing after the mark is waited for.
    #[test]
    fn a_token_cut_short_by_the_workers_end_does_not_take_the_place_of_the_one_before() {
        for end in ["", WORKER_ENDED] {
            let mut out = format_refresh_token_line("rt-whole");
            out.push_str(format_refresh_token_line("rt-cut").trim_end());
            out.push_str(end);
            let latest = Arc::new(Mutex::new(None));
            let mut passed = Vec::new();
            pump_worker_stdout(out.as_bytes(), Arc::clone(&latest), &mut passed);
            assert_eq!(*latest.lock().unwrap(), Some("rt-whole".to_string()));
            assert!(passed.is_empty());
        }
    }

    /// Three workers one after the other, each noting the token it was started with: the first tells a
    /// token and crashes, the second tells of a sign-out and crashes, the third ends. A program that
    /// the first starts sees no pipe.
    #[test]
    fn a_token_told_reaches_the_next_worker_and_one_that_was_signed_out_no_other() {
        let dir = TestDir::new("tokens");
        let (code, starts) = supervise_stand_ins(&dir, "tells-tokens");
        assert_eq!((code, starts), (0, 3));
        let noted = |name: &str| fs::read_to_string(dir.0.join(name)).unwrap_or_default();
        assert_eq!(noted("tokens"), "none\nmade-up\nnone\n");
        #[cfg(target_os = "linux")]
        assert_eq!(noted("inherited"), "no\n");
    }

    #[test]
    fn a_worker_that_dies_after_a_refused_login_is_started_once() {
        let dir = TestDir::new("refused");
        assert_eq!(supervise_stand_ins(&dir, "refused"), (1, 1));
        assert_eq!(dir.names(), ["starts"], "the heartbeat file is gone");
    }

    #[test]
    fn a_worker_that_dies_in_its_call_is_started_three_times_and_one_that_finishes_once() {
        let dies = TestDir::new("dies");
        assert_eq!(supervise_stand_ins(&dies, "dies"), (1, 3));
        let finishes = TestDir::new("finishes");
        assert_eq!(supervise_stand_ins(&finishes, "finishes"), (0, 1));
    }

    /// A stand-in worker's call: it goes on until `sign` says that the supervisor is gone, and is
    /// then left the way the window leaves it. Returns once the window may go.
    fn call_until_the_supervisor_goes(sign: &str, pulse: &Arc<WorkerPulse>, dir: &Path) {
        struct StandIn<'a> {
            pulse: &'a WorkerPulse,
            leave: mpsc::Sender<()>,
            call: JoinHandle<()>,
        }
        impl Ends for StandIn<'_> {
            fn say_ended(&mut self) {
                self.pulse.ended("left");
            }
            fn send_leave(&mut self) {
                let _ = self.leave.send(());
            }
            fn running(&self) -> bool {
                !self.call.is_finished()
            }
            fn shut_layer_down(&mut self) {}
        }

        let (goes, gone) = mpsc::channel();
        match sign {
            "either" => crate::parent::when_supervisor_goes(move || {
                let _ = goes.send(());
            }),
            "its-pipe-ends" => {
                std::thread::spawn(move || {
                    crate::parent::wait_for_end_of_input(std::io::stdin());
                    let _ = goes.send(());
                });
            }
            "its-process-ends" => {
                let wait = crate::parent::end_of_parent().unwrap();
                std::thread::spawn(move || {
                    wait();
                    let _ = goes.send(());
                });
            }
            other => panic!("no sign {other:?}"),
        }
        let left = dir.join("left");
        let (leave, asked) = mpsc::channel();
        let call = std::thread::spawn(move || {
            asked.recv().unwrap();
            std::thread::sleep(Duration::from_millis(50));
            fs::write(left, "Leave").unwrap();
        });
        fs::write(dir.join("in-a-call"), "").unwrap();
        // Not for ever, for the case that nothing tells it.
        if gone.recv_timeout(Duration::from_secs(12)).is_err() {
            return;
        }
        let mut ends = StandIn { pulse, leave, call };
        Exit::default().finish(Asked::SupervisorGone, &mut ends);
    }

    const STAND_IN_SUPERVISOR: &str = "PYLON_TEST_STAND_IN_SUPERVISOR";

    /// Not a test of its own: the supervisor process that the test below kills. It passes at once
    /// in an ordinary run.
    #[test]
    fn stand_in_supervisor_process() {
        let (Ok(does), Ok(dir)) = (
            std::env::var(STAND_IN_SUPERVISOR),
            std::env::var(STAND_IN_DIR),
        ) else {
            return;
        };
        // Forgotten, so that the folder is left to the test, which reads it.
        let dir = std::mem::ManuallyDrop::new(TestDir(dir.into()));
        supervise_stand_ins(&dir, &does);
    }

    /// Kills a supervisor whose worker is in a call and notices only `sign`: how long the worker
    /// ran on, or `None` when it did for 5 s, and what its call was told.
    fn kill_the_supervisor_of_a_call(sign: &str) -> (Option<Duration>, String) {
        let dir = TestDir::new(sign);
        let mut command = Command::new(std::env::current_exe().unwrap());
        #[cfg(target_os = "linux")]
        end_with_this_thread(&mut command);
        let mut supervisor = command
            .args(["--exact", "supervisor::tests::stand_in_supervisor_process"])
            .env(STAND_IN_SUPERVISOR, format!("calls-until-{sign}"))
            .env(STAND_IN_DIR, &dir.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The worker has this pipe too: it ends when both processes have.
        let mut said = supervisor.stderr.take().unwrap();
        let from = Instant::now();
        while !dir.0.join("in-a-call").exists() {
            assert!(from.elapsed() < Duration::from_secs(10), "no call");
            std::thread::sleep(Duration::from_millis(5));
        }
        supervisor.kill().unwrap();
        supervisor.wait().unwrap();
        let killed = Instant::now();
        let (ended, end) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let _ = std::io::copy(&mut said, &mut std::io::sink());
            let _ = ended.send(killed.elapsed());
        });
        let ran_on = end.recv_timeout(Duration::from_secs(5)).ok();
        let told = fs::read_to_string(dir.0.join("left")).unwrap_or_default();
        // It ends by itself, so that nothing is left running.
        reader.join().unwrap();
        (ran_on, told)
    }

    #[test]
    fn a_worker_whose_supervisor_is_killed_leaves_its_call_and_exits_within_5_s() {
        let (ran_on, told) = kill_the_supervisor_of_a_call("either");
        assert!(ran_on.is_some(), "the worker went on");
        assert_eq!(told, "Leave");
    }

    #[test]
    fn the_end_of_its_input_alone_tells_a_worker_that_its_supervisor_was_killed() {
        let (ran_on, told) = kill_the_supervisor_of_a_call("its-pipe-ends");
        assert!(ran_on.is_some(), "the worker went on");
        assert_eq!(told, "Leave");
    }

    #[test]
    fn the_end_of_the_process_alone_tells_a_worker_that_its_supervisor_was_killed() {
        let (ran_on, told) = kill_the_supervisor_of_a_call("its-process-ends");
        assert!(ran_on.is_some(), "the worker went on");
        assert_eq!(told, "Leave");
    }

    /// Stops the supervisor and its worker together for `stopped` (the same signal sequence as
    /// stopping and resuming a foreground terminal job) after startup grace has elapsed, then
    /// returns how many workers were started and whatever the supervisor wrote to stderr.
    #[cfg(target_os = "linux")]
    fn stop_and_continue_the_job(stopped: Duration) -> (usize, String) {
        use std::{io::Read as _, os::unix::process::CommandExt as _};
        let dir = TestDir::new(&format!("job-{}", stopped.as_millis()));
        let mut command = Command::new(std::env::current_exe().unwrap());
        let mut supervisor = end_with_this_thread(&mut command)
            .args(["--exact", "supervisor::tests::stand_in_supervisor_process"])
            .arg("--nocapture")
            .env(STAND_IN_SUPERVISOR, "healthy")
            .env(STAND_IN_DIR, &dir.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let group = -(supervisor.id() as i32);
        // Wait past the 12 s startup grace so heartbeat timeouts are active.
        std::thread::sleep(Duration::from_millis(13_300));
        // SAFETY: signals are sent only to the process group created by this test.
        unsafe { libc::kill(group, libc::SIGSTOP) };
        std::thread::sleep(stopped);
        // SAFETY: as above.
        unsafe { libc::kill(group, libc::SIGCONT) };
        std::thread::sleep(Duration::from_secs(3));
        let starts = fs::read_to_string(dir.0.join("starts")).unwrap();
        let starts = starts.lines().count();
        // SAFETY: as above; terminates only this test's process group.
        unsafe { libc::kill(group, libc::SIGKILL) };
        supervisor.wait().unwrap();
        let mut said = String::new();
        let _ = supervisor.stderr.take().unwrap().read_to_string(&mut said);
        (starts, said)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_job_that_was_stopped_with_its_supervisor_goes_on_with_the_same_worker() {
        let (starts, said) = stop_and_continue_the_job(Duration::from_secs(7));
        assert_eq!(
            starts,
            1,
            "worker must not be restarted after both processes stopped together; supervisor said: {:?}",
            said.trim()
        );
    }

    #[test]
    fn appimage_env_strip_removes_variable_when_only_appdir_entries_remain() {
        assert_eq!(
            strip_appdir_entries("/tmp/.mount_Pylon/usr/lib", "/tmp/.mount_Pylon"),
            EnvUpdate::Remove
        );
        assert_eq!(
            strip_appdir_entries(
                "/tmp/.mount_Pylon:/tmp/.mount_Pylon/usr/lib:",
                "/tmp/.mount_Pylon/"
            ),
            EnvUpdate::Remove
        );
    }

    #[test]
    fn appimage_env_strip_keeps_non_appdir_entries_and_avoids_prefix_collision() {
        assert_eq!(
            strip_appdir_entries(
                "/tmp/.mount_Pylon/usr/lib:/tmp/.mount_Pylon2/usr/lib:/usr/lib",
                "/tmp/.mount_Pylon"
            ),
            EnvUpdate::Set("/tmp/.mount_Pylon2/usr/lib:/usr/lib".into())
        );
        assert_eq!(
            strip_appdir_entries(
                "/tmp/.mount_Pylon2/bin:/usr/local/bin:/usr/bin",
                "/tmp/.mount_Pylon"
            ),
            EnvUpdate::Unchanged
        );
        assert_eq!(
            strip_appdir_entries("/usr/share:/usr/local/share", ""),
            EnvUpdate::Unchanged
        );
        assert_eq!(
            strip_appdir_entries("/usr/share:/usr/local/share", "/"),
            EnvUpdate::Unchanged
        );
    }

    #[test]
    fn appimage_env_sanitization_applies_remove_set_and_unchanged_to_command() {
        use std::ffi::OsStr;

        let mut cmd = Command::new("pylon");
        apply_appimage_env_sanitization(&mut cmd, Some("/tmp/.mount_Pylon/"), |var| match var {
            "LD_LIBRARY_PATH" => Some("/tmp/.mount_Pylon/usr/lib:".into()),
            "PATH" => Some("/tmp/.mount_Pylon/usr/bin:/usr/bin".into()),
            "XDG_DATA_DIRS" => Some("/usr/local/share:/usr/share".into()),
            "GSETTINGS_SCHEMA_DIR" => Some("/tmp/.mount_Pylon".into()),
            _ => None,
        });
        let updates: Vec<(&OsStr, Option<&OsStr>)> = cmd.get_envs().collect();
        assert_eq!(
            updates,
            vec![
                (OsStr::new("GSETTINGS_SCHEMA_DIR"), None),
                (OsStr::new("LD_LIBRARY_PATH"), None),
                (OsStr::new("PATH"), Some(OsStr::new("/usr/bin"))),
            ]
        );
    }

    #[test]
    fn appimage_env_sanitization_leaves_command_untouched_when_appdir_unset_or_empty() {
        for appdir in [None, Some(""), Some("/")] {
            let mut cmd = Command::new("pylon");
            apply_appimage_env_sanitization(&mut cmd, appdir, |_| {
                Some("/tmp/.mount_Pylon/usr/lib".into())
            });
            assert_eq!(cmd.get_envs().count(), 0);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exit_status_76_relaunch_passes_update_failed_banner_and_does_not_count_as_crash() {
        let dir = TestDir::new("exit-76-banner");
        // Write a corrupt pending-update.json so apply fails and supervisor relaunches with banner.
        fs::write(
            dir.0.join(crate::updater::PENDING_UPDATE_FILE),
            b"{invalid-json",
        )
        .unwrap();

        let observed = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let obs = Arc::clone(&observed);
        let code = supervise(Program::CLIENT, &dir.0, |worker| {
            let mut list = obs.lock().unwrap();
            list.push(worker.banner.map(str::to_owned));
            if list.len() == 1 {
                sh(&format!("exit {APPLY_UPDATE_EXIT_CODE}"))
            } else {
                sh("exit 0")
            }
        });
        assert_eq!(code, 0);
        let banners = observed.lock().unwrap().clone();
        assert_eq!(banners.len(), 2);
        assert_eq!(banners[0], None);
        let relaunch_banner = banners[1].as_deref().expect("expected update error banner");
        assert!(
            crate::updater::parse_update_failed_banner(relaunch_banner).is_some(),
            "unexpected banner: {relaunch_banner}"
        );
        assert!(!dir.0.join(crate::updater::PENDING_UPDATE_FILE).exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn shutdown_flag_skips_pending_update_when_worker_exits_76() {
        use sha2::{Digest, Sha256};

        let dir = TestDir::new("exit-76-shutdown");
        let up = crate::updater::updates_dir(&dir.0);
        fs::create_dir_all(&up).unwrap();
        let installer = up.join("pylon-0.2.1.AppImage");
        let payload = b"updated-binary";
        fs::write(&installer, payload).unwrap();
        let target = dir.0.join("Pylon.AppImage");
        fs::write(&target, b"original-binary").unwrap();

        let pending = crate::updater::PendingUpdate {
            version: "0.2.1".into(),
            installer_path: installer,
            expected_sha256: hex::encode(Sha256::digest(payload)),
            expected_size: payload.len() as u64,
            install_kind: crate::updater::PendingInstallKind::AppImage {
                target_path: target.clone(),
            },
            restart: false,
        };
        crate::updater::write_pending_update(&dir.0, &pending).unwrap();

        // Pre-set shutdown flag (as SIGTERM handler does during session logout).
        let shutdown = AtomicBool::new(true);
        let code = supervise_with_options(
            Program::CLIENT,
            &dir.0,
            IN_USE_AFTER,
            None,
            &shutdown,
            |_| sh(&format!("exit {APPLY_UPDATE_EXIT_CODE}")),
        );
        assert_eq!(code, 0);
        // Target binary was NOT modified and pending-update.json was cleaned up.
        assert_eq!(fs::read(&target).unwrap(), b"original-binary");
        assert!(!dir.0.join(crate::updater::PENDING_UPDATE_FILE).exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exit_status_76_with_install_on_quit_appimage_applies_and_exits_zero() {
        use sha2::{Digest, Sha256};

        let dir = TestDir::new("exit-76-install-on-quit");
        let up = crate::updater::updates_dir(&dir.0);
        fs::create_dir_all(&up).unwrap();
        let installer = up.join("pylon-0.2.1.AppImage");
        let payload = b"updated-appimage-on-quit";
        fs::write(&installer, payload).unwrap();
        let target = dir.0.join("Pylon.AppImage");
        fs::write(&target, b"original-appimage").unwrap();

        let pending = crate::updater::PendingUpdate {
            version: "0.2.1".into(),
            installer_path: installer,
            expected_sha256: hex::encode(Sha256::digest(payload)),
            expected_size: payload.len() as u64,
            install_kind: crate::updater::PendingInstallKind::AppImage {
                target_path: target.clone(),
            },
            restart: false,
        };
        crate::updater::write_pending_update(&dir.0, &pending).unwrap();

        let lock = InstanceLock::try_acquire(&dir.0).unwrap();
        let shutdown = AtomicBool::new(false);
        let starts = Arc::new(Mutex::new(0usize));
        let starts_ref = Arc::clone(&starts);
        let code = supervise_with_options(
            Program::CLIENT,
            &dir.0,
            IN_USE_AFTER,
            Some(lock),
            &shutdown,
            |_| {
                *starts_ref.lock().unwrap() += 1;
                sh(&format!("exit {APPLY_UPDATE_EXIT_CODE}"))
            },
        );
        assert_eq!(code, 0);
        assert_eq!(*starts.lock().unwrap(), 1);
        assert_eq!(fs::read(&target).unwrap(), payload);
        assert!(!dir.0.join(crate::updater::PENDING_UPDATE_FILE).exists());
    }
}
