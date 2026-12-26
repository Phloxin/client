// Native GPUI 0.3 call client (`pylon-client`).
//
// Starts as a lightweight crash supervisor that acquires `<data_dir>/client.lock` before loading
// GPUI, FFmpeg, audio, or graphics libraries. Workers open the main window, run `pylon-core` on
// a dedicated 2-thread tokio runtime with 8 MiB worker stacks, and persist active-call recovery
// state on a background executor.

mod app;
mod call_file;
mod cli;
mod fixture;
mod place;
mod pop_out;
mod root;
mod stage_hole;
mod views;
mod window_shell;

use std::{
    fs,
    io::{BufRead, BufReader, IsTerminal},
    path::Path,
    process::{Command, ExitCode},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

use gpui::{App, Bounds, WindowBounds, WindowDecorations, WindowOptions, prelude::*, px, size};
use pylon_client_host::{
    crash::{install_panic_hook, resolve_data_dir, unbiased_now_ms},
    heartbeat::{HEARTBEAT_INTERVAL, HeartbeatWriter, WorkerPulse},
    instance::{InstanceError, InstanceLock, SecondStart, hand_off},
    layer_glue::WindowHandles,
    log_file::RotatingLogWriter,
    program::{APP_ID, Program},
    supervisor,
};
use pylon_ui::theme;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing_subscriber::EnvFilter;

use crate::{
    app::{AppStart, ClientApp, ControlCommand, SeeThroughChange},
    cli::{Cli, ParseOutcome, ProcessRole},
    root::{AlreadyRunningView, FrameStats, RootView},
};

const PROGRAM: Program = Program::CLIENT;
const MIN_WIDTH: f32 = 800.0;
const MIN_HEIGHT: f32 = 500.0;
/// With `--test-hooks`, `restart` in it has a solid window become see-through only at the next start,
/// as on Windows, and `at-once` when that is chosen, as on Linux.
const SEE_THROUGH_VAR: &str = "PYLON_CLIENT_SEE_THROUGH_CHANGE";
const LAST_HEARTBEAT_WAIT: Duration = Duration::from_millis(250);
const LIVE_STATS_INTERVAL: Duration = Duration::from_millis(500);

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match cli::parse(raw_args.iter().cloned()) {
        Ok(ParseOutcome::Help) => {
            eprintln!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(ParseOutcome::Run(c)) => *c,
        Err(err) => {
            eprintln!("{err}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };

    if let Err(err) = pylon_video_layer::check_wayland_env() {
        eprintln!("{err}");
        return ExitCode::from(2);
    }

    let data_dir = resolve_data_dir(PROGRAM, cli.data_dir.as_deref());

    // Supervisor acquires the single-instance lock before loading GPUI or media libraries.
    if cli.role == ProcessRole::Supervisor {
        let lock = match InstanceLock::try_acquire(&data_dir) {
            Ok(lock) => lock,
            Err(InstanceError::AlreadyRunning) => {
                // The window there comes forward, with the invite this start may have been given.
                return match hand_off(&data_dir, &SecondStart::new(raw_args)) {
                    Ok(_) => ExitCode::SUCCESS,
                    Err(err) => {
                        eprintln!("{}: {err}", PROGRAM.name);
                        launch_already_running_window(&data_dir, cli.stay)
                    }
                };
            }
            Err(err) => {
                eprintln!("{} supervisor: {err}", PROGRAM.name);
                return ExitCode::FAILURE;
            }
        };
        if cli.migration_eligible() {
            run_supervisor_file_import(&data_dir, cli.import_electron_from.as_deref());
        }
        return supervisor::run_supervisor_with_lock(
            PROGRAM,
            &raw_args,
            Some(&data_dir),
            Some(lock),
        );
    }

    install_panic_hook(PROGRAM, data_dir.clone());
    init_logging(&data_dir);
    for arg in &cli.ignored_args {
        tracing::warn!(arg = %arg, "ignoring unknown argument");
    }
    pylon_media::memory::return_large_blocks_to_the_system();

    if cli.already_running {
        let saved = app::load_settings(&data_dir.join("settings.json"));
        // The small window is solid: nothing of it is made to be seen through.
        theme::set_look(theme::Look {
            opacity: None,
            ..app::look_of(&saved.appearance)
        });
        run_already_running_window(cli.stay);
        return ExitCode::SUCCESS;
    }

    let pipe_token = if cli.role == ProcessRole::Worker {
        supervisor::read_initial_refresh_token_from_stdin()
    } else {
        None
    };

    run_worker(cli, data_dir, pipe_token)
}

fn log_filter() -> EnvFilter {
    EnvFilter::try_from_env("PYLON_CLIENT_LOG")
        .or_else(|_| EnvFilter::try_from_env("RUST_LOG"))
        .unwrap_or_else(|_| EnvFilter::new("info"))
}

/// Runs supervisor-side Electron file import under a scoped tracing subscriber so migration
/// warnings are persisted to `<data_dir>/logs/client.log` and the file handle is released before
/// spawning the worker process.
fn run_supervisor_file_import(data_dir: &Path, override_electron_dir: Option<&Path>) {
    let filter = log_filter();
    let to_stderr = std::io::stderr().is_terminal();
    let run = || {
        if let Err(err) =
            pylon_client_host::migration::run_file_import(data_dir, override_electron_dir)
        {
            tracing::warn!(%err, "Electron migration file import failed");
            if !to_stderr {
                eprintln!("{} migration: {err}", PROGRAM.name);
            }
        }
    };
    match RotatingLogWriter::open_client_log(data_dir, to_stderr) {
        Ok(writer) => {
            let subscriber = tracing_subscriber::fmt()
                .with_writer(writer)
                .with_ansi(false)
                .with_env_filter(filter)
                .finish();
            tracing::subscriber::with_default(subscriber, run);
        }
        Err(err) => {
            eprintln!("{}: failed to open rotating log: {err}", PROGRAM.name);
            let subscriber = tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_ansi(to_stderr)
                .with_env_filter(filter)
                .finish();
            tracing::subscriber::with_default(subscriber, run);
        }
    }
}

fn init_logging(data_dir: &Path) {
    let filter = log_filter();
    let to_stderr = std::io::stderr().is_terminal();
    match RotatingLogWriter::open_client_log(data_dir, to_stderr) {
        Ok(writer) => {
            tracing_subscriber::fmt()
                .with_writer(writer)
                .with_ansi(false)
                .with_env_filter(filter)
                .init();
        }
        Err(err) => {
            eprintln!("{}: failed to open rotating log: {err}", PROGRAM.name);
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_ansi(to_stderr)
                .with_env_filter(filter)
                .init();
        }
    }
}

fn launch_already_running_window(data_dir: &Path, stay: Option<Duration>) -> ExitCode {
    let Ok(exe) = std::env::current_exe() else {
        eprintln!("Pylon is already running.");
        return ExitCode::SUCCESS;
    };
    let mut cmd = Command::new(exe);
    cmd.arg("--already-running").arg("--data-dir").arg(data_dir);
    if let Some(dur) = stay {
        cmd.arg("--for").arg(format!("{}", dur.as_secs_f64()));
    }
    let _ = cmd.status();
    ExitCode::SUCCESS
}

fn run_already_running_window(stay: Option<Duration>) {
    gpui_platform::application()
        .with_assets(pylon_ui::PylonAssets)
        .run(move |cx: &mut App| {
            if let Err(err) = pylon_ui::init(cx) {
                tracing::warn!(%err, "failed to register Pylon fonts/key bindings");
            }
            let bounds = Bounds::centered(None, size(px(360.0), px(150.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_decorations: Some(WindowDecorations::Server),
                app_id: Some(APP_ID.to_string()),
                ..Default::default()
            };
            let handle = cx.open_window(options, |_window, cx| cx.new(AlreadyRunningView::new));
            cx.activate(true);
            if let Some(dur) = stay {
                cx.spawn(async move |cx| {
                    let _ = handle.await;
                    cx.background_executor().timer(dur).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            } else {
                handle.detach_and_log_err(cx);
            }
        });
}

fn run_worker(cli: Cli, data_dir: std::path::PathBuf, pipe_token: Option<String>) -> ExitCode {
    let is_dev_or_test = cli.fixture.is_some()
        || cli.test_hooks
        || cli.data_dir.is_some()
        || cli.already_running
        || cli.role == ProcessRole::Direct
        || cli.import_electron_from.is_some();
    if let Ok(exe_path) = std::env::current_exe()
        && let Err(err) = pylon_client_host::windows_install::register_url_protocol_if_installed(
            &exe_path,
            is_dev_or_test,
        )
    {
        tracing::warn!(%err, "failed to register pylon:// URL protocol handler");
    }

    let state_file = if cli.fixture.is_some() {
        None
    } else {
        cli.state_file
            .clone()
            .or_else(|| Some(supervisor::active_call_path(PROGRAM, &data_dir)))
    };

    let pulse = WorkerPulse::new();
    let writer = match cli.heartbeat_file.clone() {
        Some(path) => match HeartbeatWriter::start(PROGRAM, Arc::clone(&pulse), path) {
            Ok(w) => Some(w),
            Err(err) => {
                eprintln!("{}: heartbeat thread failed: {err}", PROGRAM.name);
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    let exit_code = Arc::new(AtomicU8::new(0));
    let stats = Arc::new(Mutex::new(FrameStats::default()));
    let live_snapshot: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));

    let control_rx = if cli.test_hooks {
        start_control_reader(&cli)
    } else {
        None
    };

    let stats_run = Arc::clone(&stats);
    let live_snapshot_run = Arc::clone(&live_snapshot);
    let stats_file = cli.stats_file.clone();
    let stats_file_live = cli.stats_file.clone();
    let fixture_name = cli.fixture.clone();
    let fixture_name_live = cli.fixture.clone();
    let stay = cli.stay;
    let exit_code_run = Arc::clone(&exit_code);
    let pulse_run = Arc::clone(&pulse);

    gpui_platform::application()
        .with_assets(pylon_ui::PylonAssets)
        .run(move |cx: &mut App| {
            if let Err(err) = pylon_ui::init(cx) {
                tracing::warn!(%err, "failed to register Pylon fonts/key bindings");
            }

            // Interface thread heartbeat runs on a timer so minimized/covered windows stay alive.
            pulse_run.beat_window(unbiased_now_ms());
            let beats = Arc::clone(&pulse_run);
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(HEARTBEAT_INTERVAL).await;
                    beats.beat_window(unbiased_now_ms());
                }
            })
            .detach();

            // The name Windows shows on notifications, before the first window.
            #[cfg(windows)]
            cx.set_app_identity(APP_ID, "Pylon");

            if cli.test_hooks {
                match std::env::var(SEE_THROUGH_VAR).as_deref() {
                    Ok("restart") => app::set_see_through_change(SeeThroughChange::AtRestart),
                    Ok("at-once") => app::set_see_through_change(SeeThroughChange::AtOnce),
                    _ => {}
                }
            }
            let saved = cli
                .fixture
                .is_none()
                .then(|| app::load_settings(&data_dir.join("settings.json")));
            // The first frame is drawn in it already.
            let look = saved.as_ref().map(|saved| app::look_of(&saved.appearance));
            let look = look.unwrap_or_default();
            theme::set_look(look);
            let options = WindowOptions {
                window_bounds: Some(place::to_open_at(saved.as_ref(), cx)),
                window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
                window_background: app::behind(&look),
                window_decorations: Some(WindowDecorations::Server),
                app_id: Some(APP_ID.to_string()),
                inactive_frame_interval: None,
                low_power_frame_interval: None,
                thermal_frame_interval: None,
                ..Default::default()
            };

            let cli_win = cli.clone();
            let data_win = data_dir.clone();
            let state_win = state_file.clone();
            let pipe_win = pipe_token.clone();
            let pulse_win = Arc::clone(&pulse_run);
            let exit_win = Arc::clone(&exit_code_run);
            let stats_win = Arc::clone(&stats_run);

            let handle = cx.open_window(options, move |window, cx| {
                let handles = WindowHandles::of(window);
                window.set_window_title(pylon_client_state::APP_TITLE);
                let app = cx.new(|cx| {
                    ClientApp::start(
                        AppStart {
                            cli: cli_win,
                            data_dir: data_win,
                            state_file: state_win,
                            pipe_token: pipe_win,
                            pulse: pulse_win,
                            exit_code: exit_win,
                            handles,
                            window: window.window_handle(),
                        },
                        cx,
                    )
                });

                // Forward OS wake notifications to the core so sockets and media recover immediately.
                let wake_app = app.downgrade();
                cx.on_system_wake(move |cx| {
                    let _ = wake_app.update(cx, |app, cx| app.notify_system_wake(cx));
                })
                .detach();

                app.update(cx, |_, cx| {
                    cx.observe_window_bounds(window, |app, window, cx| {
                        app.window_moved(place::of(window), cx);
                    })
                    .detach();
                    cx.observe_keystrokes(|app, _, _, _| app.input_seen())
                        .detach();
                });

                // Last-chance teardown hook for Windows `WM_ENDSESSION` and direct app quits.
                let quit_app = app.downgrade();
                cx.on_app_quit(move |cx| {
                    let _ = quit_app.update(cx, |app, _| app.on_app_quit());
                    async {}
                })
                .detach();

                // Graceful window close: show "Leaving…", send `Shutdown`, wait for `Ended` or 9 s.
                let close_app = app.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    close_app
                        .update(cx, |app, cx| app.begin_quit(cx))
                        .unwrap_or(true)
                });

                cx.new(|cx| RootView::new(app, stats_win, window, cx))
            });

            cx.activate(true);

            // Drive `--test-hooks` control pipe, live periodic `--stats-file` updates, and `--for`.
            cx.spawn(async move |cx| {
                let Ok(window_handle) = handle.await else {
                    if stay.is_some() {
                        cx.update(|cx| cx.quit());
                    }
                    return;
                };

                if let Some(mut rx) = control_rx {
                    let wh = window_handle;
                    cx.spawn(async move |cx| {
                        while let Some(cmd) = rx.recv().await {
                            let ok = wh.update(cx, |root, window, cx| {
                                root.apply_control_command(cmd, window, cx);
                            });
                            if ok.is_err() {
                                break;
                            }
                        }
                    })
                    .detach();
                }

                if let Some(stats_path) = stats_file_live {
                    let wh = window_handle;
                    let stats_ref = Arc::clone(&stats_run);
                    let snap_ref = Arc::clone(&live_snapshot_run);
                    cx.spawn(async move |cx| {
                        loop {
                            let updated = wh.update(cx, |root, _window, cx| {
                                root.app().read(cx).live_stats_json()
                            });
                            match updated {
                                Ok(live) => {
                                    if let Ok(mut guard) = snap_ref.lock() {
                                        *guard = Some(live.clone());
                                    }
                                    let payload = build_stats_payload(
                                        &stats_ref,
                                        fixture_name_live.as_deref(),
                                        Some(&live),
                                    );
                                    let path = stats_path.clone();
                                    cx.background_executor()
                                        .spawn(async move {
                                            write_stats_payload_atomic(&path, &payload);
                                        })
                                        .detach();
                                }
                                Err(_) => break,
                            }
                            cx.background_executor().timer(LIVE_STATS_INTERVAL).await;
                        }
                    })
                    .detach();
                }

                if let Some(stay_dur) = stay {
                    cx.background_executor().timer(stay_dur).await;
                    let _ = window_handle.update(cx, |root, window, cx| {
                        if let Ok(mut guard) = live_snapshot_run.lock() {
                            *guard = Some(root.app().read(cx).live_stats_json());
                        }
                        root.apply_control_command(ControlCommand::Quit, window, cx);
                    });
                }
            })
            .detach();
        });

    if let Some(path) = stats_file {
        let live = live_snapshot.lock().ok().and_then(|g| g.clone());
        let payload = build_stats_payload(&stats, fixture_name.as_deref(), live.as_ref());
        write_stats_payload_atomic(&path, &payload);
    }
    if let Some(writer) = writer {
        writer.finish(LAST_HEARTBEAT_WAIT);
    }

    ExitCode::from(exit_code.load(Ordering::Acquire))
}

fn start_control_reader(cli: &Cli) -> Option<UnboundedReceiver<ControlCommand>> {
    if let Some(fd) = cli.control_fd {
        #[cfg(unix)]
        {
            use std::os::fd::FromRawFd;
            let (tx, rx) = unbounded_channel();
            // SAFETY: `--control-fd` is explicitly passed by a test harness that opened `fd`
            // for this child process to read JSON-line commands from.
            let file = unsafe { fs::File::from_raw_fd(fd) };
            spawn_line_reader("pylon-control-fd", move || read_control_stream(file, &tx));
            return Some(rx);
        }
        #[cfg(not(unix))]
        {
            tracing::warn!(fd, "--control-fd is only supported on Unix platforms");
            return None;
        }
    }

    if let Some(path) = cli.control_pipe.clone() {
        let (tx, rx) = unbounded_channel();
        spawn_line_reader("pylon-control-pipe", move || {
            while !tx.is_closed() {
                match fs::File::open(&path) {
                    Ok(file) => {
                        read_control_stream(file, &tx);
                        // Brief pause before re-opening a FIFO after a writer closes its end.
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(err) => {
                        tracing::warn!(path = %path.display(), %err, "control pipe open failed");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });
        return Some(rx);
    }

    // In direct mode (no supervisor), stdin is not owned by the supervisor lifeline and can carry
    // `--test-hooks` JSON-line control commands directly.
    if cli.role == ProcessRole::Direct && !std::io::stdin().is_terminal() {
        let (tx, rx) = unbounded_channel();
        spawn_line_reader("pylon-control-stdin", move || {
            read_control_stream(std::io::stdin().lock(), &tx);
        });
        return Some(rx);
    }

    None
}

fn spawn_line_reader(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(f);
}

fn read_control_stream(reader: impl std::io::Read, tx: &UnboundedSender<ControlCommand>) {
    let mut buf = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        match buf.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<ControlCommand>(trimmed) {
                    Ok(cmd) => {
                        if tx.send(cmd).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(%err, line = trimmed, "ignoring invalid control command");
                    }
                }
            }
        }
    }
}

fn build_stats_payload(
    stats: &Mutex<FrameStats>,
    fixture: Option<&str>,
    live: Option<&Value>,
) -> Value {
    let Ok(st) = stats.lock() else {
        return json!({});
    };
    let elapsed_ms = st.started.elapsed().as_millis() as u64;
    let mut times = st.render_times_us.clone();
    times.sort_unstable();
    let percentile = |p: f64| -> u64 {
        if times.is_empty() {
            return 0;
        }
        let idx = ((times.len() - 1) as f64 * p).round() as usize;
        times[idx.min(times.len() - 1)]
    };
    let mean = if times.is_empty() {
        0.0
    } else {
        times.iter().sum::<u64>() as f64 / times.len() as f64
    };
    let fps = if elapsed_ms > 0 {
        st.frame_count as f64 / (elapsed_ms as f64 / 1000.0)
    } else {
        0.0
    };
    let mut payload = json!({
        "fixture": fixture,
        "frame_count": st.frame_count,
        "elapsed_ms": elapsed_ms,
        "fps": fps,
        "window_width": st.window_width,
        "window_height": st.window_height,
        "scale_factor": st.scale_factor,
        "render_us_samples": times.len(),
        "render_us_min": times.first().copied().unwrap_or(0),
        "render_us_p50": percentile(0.50),
        "render_us_p95": percentile(0.95),
        "render_us_max": times.last().copied().unwrap_or(0),
        "render_us_mean": mean,
    });
    if let (Some(dst), Some(Value::Object(extra))) = (payload.as_object_mut(), live) {
        for (k, v) in extra {
            dst.insert(k.clone(), v.clone());
        }
    }
    payload
}

fn write_stats_payload_atomic(path: &Path, payload: &Value) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(payload) {
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        if fs::write(&tmp, &text).is_ok() && fs::rename(&tmp, path).is_ok() {
            return;
        }
        let _ = fs::remove_file(&tmp);
        let _ = fs::write(path, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_file_import_persists_migration_warnings_to_client_log() {
        let root = std::env::temp_dir().join(format!(
            "pylon-supervisor-mig-log-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let data_dir = root.join("native");
        let electron_dir = root.join("electron");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&electron_dir).unwrap();
        fs::write(electron_dir.join("servers.json"), "{not-valid-json").unwrap();

        run_supervisor_file_import(&data_dir, Some(&electron_dir));

        let log_path = data_dir.join("logs").join("client.log");
        let log_text = fs::read_to_string(&log_path).expect("client.log written by supervisor");
        assert!(
            log_text.contains("failed to read or decrypt Electron servers.json"),
            "expected migration warning in client.log, got: {log_text}"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
