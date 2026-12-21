// Headless voice and video call orchestration shared by `pylon-voice-cli` and `pylon-native-viewer`.

pub mod args;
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

use std::{
    io::IsTerminal,
    process::ExitCode,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::Value;
use tracing_subscriber::EnvFilter;

pub use pylon_media::{
    RecvCodec, SinkId,
    video::{
        decode::{DecodeAdapter, DecodeProbe, DecodedFrame, GpuDevice, SurfaceLayout},
        present::{FrameOutput, PresentationFeedback},
        watch::{VideoKind, WatchedRow},
    },
};

pub type FeedbackCallback = Box<dyn FnOnce(Arc<dyn PresentationFeedback>) + Send>;

pub struct CustomVideoOutput {
    pub output: Box<dyn FrameOutput<DecodedFrame>>,
    pub device: Option<GpuDevice>,
    pub layout: SurfaceLayout,
    pub on_feedback: Option<FeedbackCallback>,
}

pub type VideoOutputBuilder =
    Box<dyn FnMut(&DecodeProbe, &DecodeAdapter) -> Result<CustomVideoOutput, String> + Send>;

#[derive(Debug, Clone)]
pub struct MemberSummary {
    pub client_id: String,
    pub display_name: String,
    pub muted: bool,
    pub deafened: bool,
}

#[derive(Debug, Clone)]
pub enum CallCommand {
    SetMuted(bool),
    SetDeafened(bool),
    Leave,
}

#[derive(Debug, Clone)]
pub enum CallEvent {
    Joined {
        channel_id: String,
        channel_name: String,
        me: String,
    },
    Members(Vec<MemberSummary>),
    VideoSinkAdded {
        sink: SinkId,
        client: u64,
        member_name: String,
        kind: VideoKind,
        stream_key: Option<String>,
        codec: RecvCodec,
    },
    VideoSinkRemoved(SinkId),
    VideoStats(Vec<WatchedRow>),
    AudioState {
        muted: bool,
        deafened: bool,
    },
    VideoRecoveryNeeded(String),
    SessionHeartbeat,
}

pub type CallEventSink = Arc<dyn Fn(CallEvent) + Send + Sync>;

#[derive(Default)]
pub struct CallHooks {
    pub video_output: Option<VideoOutputBuilder>,
    pub commands: Option<tokio::sync::mpsc::UnboundedReceiver<CallCommand>>,
    pub events: Option<CallEventSink>,
    pub quiet_stdout: bool,
}

static QUIET_STDOUT: AtomicBool = AtomicBool::new(false);

pub(crate) struct QuietGuard(bool);

impl QuietGuard {
    pub(crate) fn set(quiet: bool) -> Self {
        Self(QUIET_STDOUT.swap(quiet, Ordering::AcqRel))
    }
}

impl Drop for QuietGuard {
    fn drop(&mut self) {
        QUIET_STDOUT.store(self.0, Ordering::Release);
    }
}

/// The process's start: the clock the presenter's `timestamp_us` and the counting output's
/// microseconds count from.
pub fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// One JSON line on stdout, stamped with the wall clock in milliseconds since the Unix epoch
/// (`t_ms`) so lines from two programs can be laid side by side. Suppressed when `quiet_stdout`
/// is enabled by a GUI host.
pub(crate) fn emit(mut line: Value) {
    if QUIET_STDOUT.load(Ordering::Acquire) {
        return;
    }
    if let Value::Object(fields) = &mut line {
        let t_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        fields.insert("t_ms".into(), t_ms.into());
    }
    println!("{line}");
}

/// Joins a voice channel using the default CLI counting video output and stdout JSON reporting.
pub async fn join(args: args::Join, password: String) -> Result<(), String> {
    join_with_hooks(args, password, CallHooks::default()).await
}

/// Joins a voice channel with optional native video output, event sink, and control commands.
pub async fn join_with_hooks(
    args: args::Join,
    password: String,
    hooks: CallHooks,
) -> Result<(), String> {
    session::join_with_hooks(args, password, hooks).await
}

/// Entry point for the headless `pylon-voice-cli` binary.
pub fn cli_main() -> ExitCode {
    epoch();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(
            EnvFilter::try_from_env("PYLON_VOICE_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let join_args = match args::parse(std::env::args().skip(1)) {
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
    match runtime.block_on(join(join_args, password)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error}");
            ExitCode::FAILURE
        }
    }
}
