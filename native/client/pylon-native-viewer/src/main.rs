mod cli;
mod crash;
mod supervisor;
mod test_source;
mod viewer;

use std::{io::IsTerminal, process::ExitCode};

use tracing_subscriber::EnvFilter;

use crate::{
    cli::{Mode, ParseOutcome, ProcessRole},
    crash::{install_panic_hook, resolve_data_dir},
};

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

    // Wayland-first refusal on Linux before initializing GPUI or spawning a worker (§3.5).
    if let Err(err) = pylon_video_layer::check_wayland_env() {
        eprintln!("{err}");
        return ExitCode::from(2);
    }

    // Supervisor parent runs BEFORE loading GPUI, FFmpeg, audio, or graphics drivers (Ruling 89).
    if cli.common.role == ProcessRole::Supervisor {
        return supervisor::run_supervisor(&raw_args, cli.common.data_dir.as_deref());
    }

    let data_dir = resolve_data_dir(cli.common.data_dir.as_deref());
    install_panic_hook(data_dir.clone());

    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(
            EnvFilter::try_from_env("PYLON_VIEWER_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let password = if matches!(cli.mode, Mode::Join(_)) {
        match std::env::var(pylon_call_core::args::PASSWORD_VAR) {
            Ok(pw) if !pw.is_empty() => Some(pw),
            _ => {
                eprintln!(
                    "set {} to the account's password",
                    pylon_call_core::args::PASSWORD_VAR
                );
                return ExitCode::from(2);
            }
        }
    } else {
        None
    };

    match viewer::run_viewer(cli, password, data_dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("pylon-native-viewer: {err}");
            ExitCode::FAILURE
        }
    }
}
