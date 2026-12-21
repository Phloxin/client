// A headless voice client. `devices` lists the audio devices (and with `--watch` their changes).
// `join` logs in over REST, opens the backend's event socket, joins a voice channel and gets its
// voice ticket the way the Electron client does (op 5, then op 7; op 14 when the backend already
// has us in voice), opens the voice socket, sends Identify and SetCapabilities, and holds the
// session until Ctrl-C or `--for`. Then it leaves as the Electron client leaves: the microphone
// pauses, the devices stop (the playback fading out), its sinks and transports close, the voice
// socket closes, then op 5 out of voice.
//
// In the session it joins the call's MLS group (`e2ee`), makes one receive transport and a sink
// for each other member's microphone (`media`, `sinks`), and counts what it receives, decrypted,
// once a second (`report`). With `--watch` it receives other members' webcams or shares too,
// decodes them and presents them to an output that only counts (`watch`). With `--speaker` it
// plays every sink through the playout's jitter buffers and one mixer on the output device's
// real-time thread (`playback`, `audio`). Without
// `--tone` or `--mic` it sends nothing and joins muted; with one, it joins unmuted and sends a
// test tone or the input device captured as its microphone (`mic`): a send transport, a
// Microphone source, the audio sealed for the call, its speaking state reported.
//
//   PYLON_PASSWORD=... pylon-voice-cli join --user <name> --channel <id or name> [--for <s>]
//       [--dump-opus <dir>] [--tone [<hz>]] [--tone-pattern steady|beeps]
//       [--mic [<device>]] [--speaker [<device>]] [--gain <sender>=<g>]... [--volume <g>]
//       [--echo-cancellation on|off] [--noise-suppression on|off] [--gain-control on|off]
//       [--gate on|off] [--gate-threshold <0..100>] [--mic-gain <dB>] [--profile speech|hifi]
//       [--echo-reference own|loopback]
//   pylon-voice-cli devices [--watch] [--for <s>]
//
// Logs go to stderr (PYLON_VOICE_LOG sets the filter, default `info`). Stdout carries one JSON
// line per event: the session, the channel's members and each change to them, the call's
// encryption status, the transports and the sinks, each sink's counts every second, with a
// microphone its source, its speaking state, its counts and its processing chain's figures every
// second, with devices what happens to them and their figures every second, with `--speaker`
// each stream's playout statistics and the output callback's every second, the end. Keys are
// never printed or logged.

mod args;
mod audio;
mod capture;
mod dial;
mod e2ee;
mod events;
mod media;
mod mic;
mod net;
mod path;
mod report;
mod session;
mod sinks;
mod timers;
mod video_caps;
mod watch;

use std::{io::IsTerminal, process::ExitCode};

use serde_json::Value;
use tracing_subscriber::EnvFilter;

/// The process's start: the clock the presenter's `timestamp_us` and the counting output's
/// microseconds count from.
fn epoch() -> std::time::Instant {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(std::time::Instant::now)
}

/// One JSON line on stdout, stamped with the wall clock in milliseconds since the Unix epoch
/// (`t_ms`) so lines from two programs can be laid side by side. `println!` holds stdout's lock for
/// the line, so lines from the report thread and the session never interleave.
fn emit(mut line: Value) {
    if let Value::Object(fields) = &mut line {
        let t_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        fields.insert("t_ms".into(), t_ms.into());
    }
    println!("{line}");
}

fn main() -> ExitCode {
    epoch();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(
            EnvFilter::try_from_env("PYLON_VOICE_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let join = match args::parse(std::env::args().skip(1)) {
        Ok(args::Command::Join(join)) => join,
        Ok(args::Command::Devices(devices)) => return audio::devices(devices),
        Ok(args::Command::Help) => {
            eprintln!("{}", args::USAGE);
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{error}\n\n{}", args::USAGE);
            return ExitCode::from(2);
        }
    };
    let password = match std::env::var(args::PASSWORD_VAR) {
        Ok(password) if !password.is_empty() => password,
        _ => {
            eprintln!("set {} to the account's password", args::PASSWORD_VAR);
            return ExitCode::from(2);
        }
    };

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!("tokio runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(session::join(join, password)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error}");
            ExitCode::FAILURE
        }
    }
}
