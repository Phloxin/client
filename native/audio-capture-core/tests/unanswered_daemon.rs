//! Device lists, device watches and streams against a "daemon" that takes the connection and
//! never answers, as a PipeWire that has hung or been stopped by a signal does: each gives up
//! within its stated time and says so. A stop during setup is not exercised here: nothing in the
//! public calls can stop a setup before it returns.
//!
//! The fake is a Unix socket of its own that this process alone connects to (PIPEWIRE_REMOTE,
//! set before anything here touches PipeWire); no real daemon is involved.

#![cfg(target_os = "linux")]

use std::os::unix::net::UnixListener;
use std::thread;
use std::time::{Duration, Instant};

use audio_capture_core::{list_devices, open_input, open_output, watch_devices, InputConfig, OutputConfig};

/// Accepts every connection on a socket of its own and holds it, reading and answering nothing.
fn silent_daemon() -> std::path::PathBuf {
  // A socket path must be short: the temporary directory, not the target directory.
  let dir = std::env::temp_dir().join(format!("acc-silent-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let path = dir.join("pipewire-0");
  let listener = UnixListener::bind(&path).unwrap();
  thread::spawn(move || {
    let mut held = Vec::new();
    for connection in listener.incoming() {
      held.push(connection);
    }
  });
  path
}

/// Runs `setup` on a thread of its own and returns its error and how long it took, or panics if
/// it has not returned by `limit`.
fn gives_up_by<T: Send + 'static>(name: &'static str, limit: Duration, setup: impl FnOnce() -> Result<T, String> + Send + 'static) -> thread::JoinHandle<(String, Duration)> {
  thread::spawn(move || {
    let (tx, rx) = std::sync::mpsc::channel();
    let started = Instant::now();
    thread::spawn(move || {
      let result = setup().err();
      let _ = tx.send(result);
    });
    match rx.recv_timeout(limit) {
      Ok(Some(e)) => (e, started.elapsed()),
      Ok(None) => panic!("{name} opened against a daemon that never answers"),
      Err(_) => panic!("{name} had not returned after {limit:?}"),
    }
  })
}

#[test]
fn setup_against_a_daemon_that_never_answers_ends_in_its_stated_time_with_an_error() {
  let path = silent_daemon();
  // SAFETY: set before any thread of this process reads the environment or touches PipeWire.
  unsafe { std::env::set_var("PIPEWIRE_REMOTE", &path) };

  let slack = Duration::from_millis(1_500);
  let checks = [
    // A list gives up at its 5 s; connecting and the teardown after come on top.
    ("list_devices", Duration::from_millis(5_250), gives_up_by("list_devices", Duration::from_secs(5) + slack, list_devices)),
    ("watch_devices", Duration::from_secs(5), gives_up_by("watch_devices", Duration::from_secs(5) + slack, || watch_devices(|_| {}))),
    ("open_input", Duration::from_secs(10), gives_up_by("open_input", Duration::from_secs(10) + slack, || open_input(InputConfig::default(), |_| {}, |_| {}))),
    (
      "open_output",
      Duration::from_secs(10),
      gives_up_by("open_output", Duration::from_secs(10) + slack, || open_output(OutputConfig::default(), |_| {}, |_| {})),
    ),
  ];
  for (name, stated, check) in checks {
    let (error, took) = check.join().unwrap_or_else(|_| panic!("{name}"));
    println!("{name}: {error:?} after {took:?}");
    assert!(took <= stated, "{name} took {took:?}, more than its {stated:?}");
    assert!(error.contains("did not answer"), "{name}: {error}");
  }
}
