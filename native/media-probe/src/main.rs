// Probes for the native media engine, run through the
// `pylon-media-host` sidecar.
//
//   media-probe                  probe 1: the engine against the node's transports, seven checks
//   media-probe viewer ...       probe 2: the sending half for a Chromium viewer
//                                (driven by viewer/run.mjs)
//   media-probe probe3 ...       probe 3: the hardware encoder against a limited link
//   media-probe chrome ...       probe 3's Chromium baseline, driven by viewer/sender.mjs
//   media-probe sync ...         the sync rig: picture and sound to a Chromium viewer that
//                                measures them (driven by viewer/sync.mjs)
//   media-probe receive          the receiving session: the engine's Opus through a router and a
//                                consumer into `pylon_media::RecvSession`, in process
//   media-probe mic              the microphone session: a beeping tone into a router as the node's,
//                                its producer's score, the speaking detection, a consumer opening it
//
// The sidecar is PYLON_MEDIA_HOST, else `pylon-media-host` beside this executable.
// PROBE_LISTEN_IP (default 127.0.0.1) is where the node's WebRtcServer and probe 3's relay listen.

mod chrome;
mod node;
mod probe1;
mod probe2;
mod probe3;
mod mic;
mod receive;
mod relay;
mod sidecar;
mod sync;

/// An environment variable parsed as `T`, or `default`.
pub fn env<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None => probe1::run().await,
        Some("viewer") => probe2::run(&args[1..]).await,
        Some("probe3") => probe3::run(&args[1..]).await,
        Some("chrome") => chrome::run(&args[1..]).await,
        Some("sync") => sync::run(&args[1..]).await,
        Some("receive") => receive::run().await,
        Some("mic") => mic::run().await,
        Some(other) => {
            eprintln!("unknown mode {other}, expected no arguments (probe 1), `viewer`, `probe3`, `chrome`, `sync`, `receive` or `mic`");
            2
        }
    };
    std::process::exit(code);
}
