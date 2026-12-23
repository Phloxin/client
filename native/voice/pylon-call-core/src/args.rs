// Command line. Hand-rolled, like the sidecar's: one subcommand and its flags. The password is
// never a flag (it would show in the process list and shell history): it comes from the
// environment only.

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use pylon_call_api::{
    Optimize, PreferredCodec, ShareOptions, ShareRequest, ShareSound, ShareTarget, VideoSettings,
};
use pylon_voice_capture::{Profile, Settings};

use pylon_voice_audio::EchoReference;
use pylon_voice_signal::{SinkLayers, SourceType};

use crate::CallCommand;

pub const USAGE: &str = "\
usage: pylon-voice-cli join --user <name> --channel <id or name> [--host <host:port>] [--for <seconds>]
                           [--dump-opus <dir>] [--tone [<hz>]] [--tone-pattern steady|beeps]
                           [--mic [<device id>|default]] [--speaker [<device id>|default]]
                           [--gain <sender id>=<0..2>]... [--volume <0..2>]
                           [--echo-cancellation on|off] [--noise-suppression on|off]
                           [--gain-control on|off] [--gate on|off] [--gate-threshold <level 0..100>]
                           [--mic-gain <dB>] [--profile speech|hifi] [--echo-reference own|loopback]
                           [--share <target>] [--share-fps <n>] [--share-height <lines>]
                           [--share-optimize motion|detail] [--share-codec auto|h264|av1]
                           [--share-sound <sound>] [--share-max-kbps <n>] [--software-encode]
                           [--camera [<camera>]] [--camera-device <camera>]
                           [--control] [--at <seconds>:<word>]...
       pylon-voice-cli devices [--watch] [--for <seconds>]

  join         log in, join the voice channel and its call's encryption, receive the others'
               microphones, leave on Ctrl-C or after --for
  --host       the backend, default pylon.cnaplab.com:8443
  --user       the account's username
  --channel    a voice channel's id, or else its name
  --for        leave after this many seconds in the channel
  --dump-opus  write each sender's decrypted Opus packets to <dir>/<client id>.opus-lp: a
               one-line text header, then per packet its length (u16, big-endian) and its bytes
  --tone       also send a test tone as this client's microphone, joining unmuted: a sine of
               <hz> (default 440), encoded as the Electron client's default microphone (mono
               Opus at 96 kbit/s, FEC and DTX on) and sealed for the call
  --tone-pattern
               beeps (the default): 300 ms of tone at the start of every second and silence
               between, in which DTX stops the sending; steady: the tone without a break
  --mic        send an input device as this client's microphone (mono, 10 ms blocks), encoded
               as --tone is, joining unmuted: a device id from `devices`, or the default input
               (followed when it changes). Not with --tone
  --speaker    play every other member's microphone on an output device: an id from `devices`,
               or the default output (followed when it changes)
  --gain       play one sender (their client id) at this gain, 0 to 2; repeatable. With --speaker
  --volume     the gain over everything played, 0 to 2. With --speaker

  The microphone's processing, with --mic, as the Electron client's settings and defaults:
  --echo-cancellation   on or off (off); needs --speaker for its reference, the canceller is off
                        without one
  --noise-suppression   RNNoise, on or off (on)
  --gain-control        on or off (off)
  --gate                the voice gate, on or off (off)
  --gate-threshold      where the gate opens, as the Electron app stores it: a level of 0 to 100
                        on its meter's scale, 0 at −60 dBFS and 100 at −5 dBFS (15, −51.75 dBFS).
                        Not what the app shows: it shows this level less 50 beside \"dB\", so a
                        threshold the app shows as \"-15 dB\" is --gate-threshold 35 (−40.75 dBFS)
  --mic-gain            a gain in dB, −30 to 30, after gain control and before the gate (0)
  --profile             speech, or hifi: echo cancellation, noise suppression and gain control off
                        whatever their flags say (speech)
  --echo-reference      the canceller's reference: own, what this program plays, taken after its
                        mixer; or loopback, everything the --speaker device plays, other programs
                        included (own)

  What is sent beside the microphone, from when the call can take it:
  --share           desktop (the desktop's own dialog asks), source:<id> (Windows: a screen or a
                    window by its id), or pattern:<width>x<height>@<fps>[:stress], a test pattern
  --share-fps, --share-height, --share-optimize, --share-codec
                    how it is encoded (60, 1080, motion, auto)
  --share-sound     off, system, others (the system's without this program), app:<pid>, or tone, the
                    test pattern's own (off)
  --share-max-kbps  the most the share may send (10000)
  --software-encode shares are encoded on the CPU
  --camera          send a camera: an id, default, or synthetic, a drawn one (default)
  --camera-device   the camera a later start-camera opens
  --control         take these words from stdin, one a line; --at says one at that many seconds
                    after the join: start-share [<target>], stop-share, pause-share on|off,
                    retune [fps=<n>] [height=<n>] [optimize=..] [codec=..] [sound=..],
                    max-kbps <n>, software-encode on|off, start-camera [<camera>], stop-camera,
                    pause-camera on|off, mute on|off, switch-channel <id or name>, leave

  devices      print the input and output devices as JSON lines; with --watch also every change
               until Ctrl-C or --for

The password is read from PYLON_PASSWORD. Logs go to stderr (filter: PYLON_VOICE_LOG, default
info); stdout carries one JSON line per event.";

pub const DEFAULT_HOST: &str = "pylon.cnaplab.com:8443";

/// The environment variable the password comes from.
pub const PASSWORD_VAR: &str = "PYLON_PASSWORD";

/// The frequency of the tone when `--tone` names none.
pub const DEFAULT_TONE_HZ: f32 = 440.0;

/// The device `--mic` or `--speaker` opens when it names none.
pub const DEFAULT_DEVICE: &str = "default";

/// When the test tone sounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TonePattern {
    /// 300 ms at the start of every second.
    Beeps,
    Steady,
}

/// The microphone's test tone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tone {
    pub hz: f32,
    pub pattern: TonePattern,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    pub host: String,
    pub user: String,
    pub channel: String,
    pub stay: Option<Duration>,
    /// Where each sender's decrypted Opus goes, if anywhere.
    pub dump_opus: Option<PathBuf>,
    /// The microphone's tone, when it sends one.
    pub tone: Option<Tone>,
    /// The input device sent as the microphone: an id, or "default".
    pub mic: Option<String>,
    /// The output device everyone is played on: an id, or "default".
    pub speaker: Option<String>,
    /// Gains by sender (client id), 0 to 2.
    pub gains: Vec<(u64, f32)>,
    /// The gain over everything played, 0 to 2.
    pub volume: Option<f32>,
    /// The microphone chain's settings, with `--mic`.
    pub processing: Settings,
    /// Where the echo canceller's reference comes from.
    pub echo_reference: EchoReference,
    /// Diagnostic: the TCP address the voice socket connects through instead of its host (a
    /// local relay that can cut it). TLS and the HTTP Host still name the voice node.
    pub voice_via: Option<String>,
    /// Diagnostic: the UDP address the media transports send to instead of the node's (a local
    /// relay that can drop, delay or move what passes).
    pub media_via: Option<SocketAddr>,
    /// Diagnostic: other members' video sources received, and what is done with them.
    pub watch: WatchVideo,
    /// What the headless program sends beside the microphone, and how it is told more.
    pub sends: Sends,
}

/// The share and the camera of the headless program. Every part of it is what a command of the
/// call says, and `words` changes it while the call runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Sends {
    /// What `start-share` shares.
    pub request: ShareRequest,
    /// Whether that starts with the call.
    pub share: bool,
    /// Whether the camera of `video` does.
    pub camera: bool,
    pub video: VideoSettings,
    /// Words to say, each this long after the join.
    pub at: Vec<(Duration, String)>,
    /// Whether words are taken from stdin.
    pub control: bool,
    /// Whether test patterns and the drawn camera are taken. No flag: the program that is for
    /// tests says so.
    pub test_sources: bool,
}

impl Default for Sends {
    fn default() -> Self {
        Self {
            request: ShareRequest {
                target: ShareTarget::AskTheDesktop,
                options: ShareOptions {
                    fps: 60,
                    height: 1080,
                    optimize: Optimize::Motion,
                    codec: PreferredCodec::Automatic,
                    sound: ShareSound::Off,
                },
            },
            share: false,
            camera: false,
            video: VideoSettings::default(),
            at: Vec::new(),
            control: false,
            test_sources: false,
        }
    }
}

impl Sends {
    /// What the call is told at its start.
    pub fn first(&self) -> Vec<CallCommand> {
        let mut commands = Vec::new();
        if self.video != VideoSettings::default() {
            commands.push(CallCommand::SetVideo(self.video.clone()));
        }
        if self.share {
            commands.push(CallCommand::StartShare(self.request.clone()));
        }
        if self.camera {
            commands.push(CallCommand::StartCamera);
        }
        commands
    }

    /// One of the words of `--control` and `--at`: what the call is told for it.
    pub fn words(&mut self, line: &str) -> Result<Vec<CallCommand>, String> {
        let line = line.trim();
        let (word, rest) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(word, rest)| (word, rest.trim()));
        let given = || match rest {
            "" => Err(format!("{word} needs a value")),
            rest => Ok(rest),
        };
        let set_video = |sends: &Self| CallCommand::SetVideo(sends.video.clone());
        Ok(match word {
            "start-share" => {
                if !rest.is_empty() {
                    self.request.target = share_target(rest)?;
                }
                vec![CallCommand::StartShare(self.request.clone())]
            }
            "stop-share" => vec![CallCommand::StopShare],
            "pause-share" => vec![CallCommand::PauseShare(on_off(given()?, word)?)],
            "retune" => {
                let mut options = self.request.options.clone();
                for change in given()?.split_whitespace() {
                    let (key, value) = change
                        .split_once('=')
                        .ok_or_else(|| format!("retune takes <key>=<value>, got {change:?}"))?;
                    share_option(&mut options, key, value)?;
                }
                self.request.options = options.clone();
                vec![CallCommand::RetuneShare(options)]
            }
            "max-kbps" => {
                self.video.share_max_bitrate_kbps = count(given()?, word)?;
                vec![set_video(self)]
            }
            "software-encode" => {
                self.video.software_only = on_off(given()?, word)?;
                vec![set_video(self)]
            }
            "start-camera" => {
                let mut commands = Vec::new();
                if !rest.is_empty() {
                    self.video.camera_device = camera_device(rest);
                    commands.push(set_video(self));
                }
                commands.push(CallCommand::StartCamera);
                commands
            }
            "stop-camera" => vec![CallCommand::StopCamera],
            "pause-camera" => vec![CallCommand::PauseCamera(on_off(given()?, word)?)],
            "mute" => vec![CallCommand::SetMuted(on_off(given()?, word)?)],
            "switch-channel" => vec![CallCommand::SwitchChannelNamed(given()?.to_owned())],
            "leave" => vec![CallCommand::Leave],
            other => return Err(format!("unknown word {other:?}")),
        })
    }
}

/// `desktop`, `source:<id>` or `pattern:..`. What a pattern or an id means is the share's to say.
fn share_target(text: &str) -> Result<ShareTarget, String> {
    if text == "desktop" {
        return Ok(ShareTarget::AskTheDesktop);
    }
    if text.starts_with("pattern:") {
        return Ok(ShareTarget::Source(format!("test:{text}")));
    }
    text.strip_prefix("source:")
        .filter(|id| !id.is_empty())
        .map(|id| ShareTarget::Source(id.to_owned()))
        .ok_or_else(|| {
            format!("a share is of desktop, source:<id> or pattern:<w>x<h>@<fps>, got {text:?}")
        })
}

/// One of the share's options, by the name its flag has after `--share-`.
fn share_option(options: &mut ShareOptions, key: &str, value: &str) -> Result<(), String> {
    match key {
        "fps" => options.fps = count(value, key)?,
        "height" => options.height = count(value, key)?,
        "optimize" => {
            options.optimize = match value {
                "motion" => Optimize::Motion,
                "detail" => Optimize::Detail,
                other => return Err(format!("optimize is motion or detail, got {other:?}")),
            }
        }
        "codec" => {
            options.codec = match value {
                "auto" => PreferredCodec::Automatic,
                "h264" => PreferredCodec::H264,
                "av1" => PreferredCodec::Av1,
                other => return Err(format!("codec is auto, h264 or av1, got {other:?}")),
            }
        }
        "sound" => {
            options.sound = match (value, value.strip_prefix("app:")) {
                ("off", _) => ShareSound::Off,
                // A test pattern has one sound of its own, whichever is asked for.
                ("system" | "tone", _) => ShareSound::System,
                ("others", _) => ShareSound::SystemWithoutPylon,
                (_, Some(app)) if !app.is_empty() => ShareSound::Apps(vec![app.to_owned()]),
                (other, _) => {
                    return Err(format!(
                        "sound is off, tone, system, others or app:<pid>, got {other:?}"
                    ));
                }
            }
        }
        other => return Err(format!("a share has no option {other:?}")),
    }
    Ok(())
}

/// The setting for a camera named on the command line.
fn camera_device(text: &str) -> Option<String> {
    (text != DEFAULT_DEVICE).then(|| text.to_owned())
}

/// A whole number over 0.
fn count(text: &str, flag: &str) -> Result<u32, String> {
    text.parse()
        .ok()
        .filter(|number| *number > 0)
        .ok_or_else(|| format!("{flag} takes a whole number over 0, got {text:?}"))
}

/// Received video (`--watch`, `--decode-adapter`) and its diagnostics (`--capture-video`,
/// `--key-frame-at`, `--layers-at`): other members' video sources received, decoded and presented
/// to an output that only counts, their packets written as they came, and timed requests to the
/// node. `receive` enables decode probing, video capabilities, and the receiving/decoding pipeline
/// independently of `kinds` (which lists source types watched automatically without an explicit
/// `Watch` command).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WatchVideo {
    /// Whether this call can receive and decode video (including explicit on-demand watches).
    pub receive: bool,
    /// Video source kinds watched automatically whenever they appear (CLI `--watch` / viewer).
    pub kinds: Vec<SourceType>,
    /// The GPU the pictures are decoded on, when not the system's: on Linux a render node's path,
    /// on Windows an adapter's index in DXGI's order or its vendor (intel, nvidia, amd).
    pub decode_adapter: Option<String>,
    /// A folder where each watched sink's packets are written, still encrypted.
    pub capture: Option<PathBuf>,
    /// Key frame requests to each watched sink's sender, this long after the sink was added.
    pub key_frames_at: Vec<Duration>,
    /// Preferred layers asked of the node for each watched sink, this long after it was added.
    pub layers_at: Vec<(Duration, SinkLayers)>,
}

impl WatchVideo {
    /// Whether received video capabilities and decoders are enabled.
    pub fn receives(&self) -> bool {
        self.receive || !self.kinds.is_empty()
    }
}

/// `<ms>`: a time after a sink was added.
fn after_ms(text: &str, flag: &str) -> Result<Duration, String> {
    text.parse()
        .map(Duration::from_millis)
        .map_err(|_| format!("{flag} takes milliseconds, got {text:?}"))
}

/// `<ms>:<spatial>[:<temporal>]`.
fn layers_at(text: &str) -> Result<(Duration, SinkLayers), String> {
    let wrong = || format!("--layers-at takes <ms>:<spatial>[:<temporal>], got {text:?}");
    let mut parts = text.split(':');
    let at = after_ms(parts.next().ok_or_else(wrong)?, "--layers-at")?;
    let spatial = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(wrong)?;
    let temporal = match parts.next() {
        None => None,
        Some(t) => Some(t.parse().map_err(|_| wrong())?),
    };
    if parts.next().is_some() {
        return Err(wrong());
    }
    Ok((at, SinkLayers { spatial, temporal }))
}

/// `devices`: list them, and with `watch` their changes.
#[derive(Debug, Clone, PartialEq)]
pub struct Devices {
    pub watch: bool,
    pub stay: Option<Duration>,
}

// Parsed once at start and moved out at once: the size of `Join` beside the others costs nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Join(Join),
    Devices(Devices),
    Help,
}

/// The device a flag names: the value after it unless that is another flag, else the default.
fn device_value(args: &mut std::iter::Peekable<impl Iterator<Item = String>>) -> String {
    args.next_if(|next| !next.starts_with("--"))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_DEVICE.to_owned())
}

/// A gain of 0 to 2.
fn gain(text: &str, flag: &str) -> Result<f32, String> {
    text.parse()
        .ok()
        .filter(|gain: &f32| (0.0..=2.0).contains(gain))
        .ok_or_else(|| format!("{flag} takes a gain of 0 to 2, got {text:?}"))
}

/// A switch: on or off.
fn on_off(text: &str, flag: &str) -> Result<bool, String> {
    match text {
        "on" => Ok(true),
        "off" => Ok(false),
        other => Err(format!("{flag} is on or off, got {other:?}")),
    }
}

/// A number within `range`.
fn number(text: &str, flag: &str, range: std::ops::RangeInclusive<f32>) -> Result<f32, String> {
    text.parse()
        .ok()
        .filter(|v: &f32| range.contains(v))
        .ok_or_else(|| {
            format!(
                "{flag} takes a number from {} to {}, got {text:?}",
                range.start(),
                range.end()
            )
        })
}

/// The gate's threshold as the Electron app stores it, 0 to 100. Anything else is refused with
/// the unit spelled out: the figure the app shows (the level less 50, labelled "dB") is the
/// likely mistake, so a figure that could be one is translated in the message.
fn gate_threshold(text: &str) -> Result<f32, String> {
    let parsed: Option<f32> = text.parse().ok().filter(|v: &f32| v.is_finite());
    if let Some(level) = parsed.filter(|v| (0.0..=100.0).contains(v)) {
        return Ok(level);
    }
    let mut message = format!(
        "--gate-threshold takes the level the Electron app stores, 0 to 100 on its meter's \
         scale (0 is −60 dBFS, 100 is −5 dBFS), got {text:?}. The app shows that level less 50 \
         beside \"dB\", which is not dBFS"
    );
    if let Some(shown) = parsed.filter(|v| (-50.0..=50.0).contains(v)) {
        message.push_str(&format!(
            ": a threshold the app shows as \"{shown} dB\" is --gate-threshold {}",
            shown + 50.0
        ));
    }
    Err(message)
}

fn seconds(text: &str, flag: &str) -> Result<Duration, String> {
    text.parse()
        .ok()
        .filter(|seconds: &f64| seconds.is_finite() && *seconds > 0.0)
        .map(Duration::from_secs_f64)
        .ok_or_else(|| format!("{flag} takes a number of seconds, got {text:?}"))
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut args = args.into_iter().peekable();
    match args.next().as_deref() {
        Some("join") => {}
        Some("devices") => return parse_devices(args),
        Some("-h" | "--help" | "help") => return Ok(Command::Help),
        Some(other) => return Err(format!("unknown command {other:?}")),
        None => return Err("no command".into()),
    }

    let mut host = None;
    let mut user = None;
    let mut channel = None;
    let mut stay = None;
    let mut dump_opus = None;
    let mut tone_hz = None;
    let mut pattern = None;
    let mut mic = None;
    let mut speaker = None;
    let mut gains = Vec::new();
    let mut volume = None;
    let mut processing = Settings::default();
    let mut processing_named = false;
    let mut echo_reference = None;
    let mut voice_via = None;
    let mut media_via = None;
    let mut watch = WatchVideo::default();
    let mut sends = Sends::default();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--host" => host = Some(value()?),
            "--user" => user = Some(value()?),
            "--channel" => channel = Some(value()?),
            "--for" => stay = Some(seconds(&value()?, "--for")?),
            "--dump-opus" => dump_opus = Some(PathBuf::from(value()?)),
            "--tone" => {
                // The frequency is optional: a value that is no flag is it.
                let hz = match args.next_if(|next| !next.starts_with("--")) {
                    None => DEFAULT_TONE_HZ,
                    Some(text) => text
                        .parse()
                        .ok()
                        .filter(|hz: &f32| (20.0..=20_000.0).contains(hz))
                        .ok_or_else(|| {
                            format!("--tone takes a frequency of 20 to 20000 Hz, got {text:?}")
                        })?,
                };
                tone_hz = Some(hz);
            }
            "--tone-pattern" => {
                pattern = Some(match value()?.as_str() {
                    "beeps" => TonePattern::Beeps,
                    "steady" => TonePattern::Steady,
                    other => {
                        return Err(format!("--tone-pattern is steady or beeps, got {other:?}"));
                    }
                });
            }
            "--mic" => mic = Some(device_value(&mut args)),
            "--speaker" => speaker = Some(device_value(&mut args)),
            "--gain" => {
                let text = value()?;
                let (sender, level) = text
                    .split_once('=')
                    .ok_or_else(|| format!("--gain takes <sender id>=<gain>, got {text:?}"))?;
                let sender = sender.parse().map_err(|_| {
                    format!("--gain takes a client id before the =, got {sender:?}")
                })?;
                gains.push((sender, gain(level, "--gain")?));
            }
            "--volume" => volume = Some(gain(&value()?, "--volume")?),
            "--echo-cancellation" => {
                processing.echo_cancellation = on_off(&value()?, &flag)?;
                processing_named = true;
            }
            "--noise-suppression" => {
                processing.noise_suppression = on_off(&value()?, &flag)?;
                processing_named = true;
            }
            "--gain-control" => {
                processing.gain_control = on_off(&value()?, &flag)?;
                processing_named = true;
            }
            "--gate" => {
                processing.gate = on_off(&value()?, &flag)?;
                processing_named = true;
            }
            "--gate-threshold" => {
                processing.gate_threshold = gate_threshold(&value()?)?;
                processing_named = true;
            }
            "--mic-gain" => {
                processing.mic_gain_db = number(&value()?, &flag, -30.0..=30.0)?;
                processing_named = true;
            }
            "--profile" => {
                processing.profile = match value()?.as_str() {
                    "speech" => Profile::Speech,
                    "hifi" => Profile::HiFi,
                    other => return Err(format!("--profile is speech or hifi, got {other:?}")),
                };
                processing_named = true;
            }
            "--echo-reference" => {
                echo_reference = Some(match value()?.as_str() {
                    "own" => EchoReference::Own,
                    "loopback" => EchoReference::Loopback,
                    other => {
                        return Err(format!(
                            "--echo-reference is own or loopback, got {other:?}"
                        ));
                    }
                });
            }
            "--share" => {
                sends.request.target = share_target(&value()?)?;
                sends.share = true;
            }
            "--share-max-kbps" => sends.video.share_max_bitrate_kbps = count(&value()?, &flag)?,
            "--share-fps" | "--share-height" | "--share-optimize" | "--share-codec"
            | "--share-sound" => {
                let key = &flag["--share-".len()..];
                share_option(&mut sends.request.options, key, &value()?)?;
            }
            "--software-encode" => sends.video.software_only = true,
            "--camera" => {
                sends.video.camera_device = camera_device(&device_value(&mut args));
                sends.camera = true;
            }
            "--camera-device" => sends.video.camera_device = camera_device(&value()?),
            "--control" => sends.control = true,
            "--at" => {
                let text = value()?;
                let (after, line) = text
                    .split_once(':')
                    .ok_or_else(|| format!("--at takes <seconds>:<word>, got {text:?}"))?;
                // Read against a copy: it is said later, and what is wrong with it is said now.
                sends.clone().words(line)?;
                sends.at.push((seconds(after, "--at")?, line.to_owned()));
            }
            // Left out of the usage: a test hook, not for everyday use.
            "--voice-via" => voice_via = Some(value()?),
            "--media-via" => {
                let text = value()?;
                media_via = Some(
                    text.parse()
                        .map_err(|_| format!("--media-via takes an ip:port, got {text:?}"))?,
                );
            }
            // Left out of the usage too: diagnostics of received video.
            "--watch" => {
                let kind = match value()?.as_str() {
                    "webcam" => SourceType::Webcam,
                    "stream" => SourceType::Stream,
                    other => return Err(format!("--watch is webcam or stream, got {other:?}")),
                };
                if !watch.kinds.contains(&kind) {
                    watch.kinds.push(kind);
                }
                watch.receive = !watch.kinds.is_empty();
            }
            "--decode-adapter" => watch.decode_adapter = Some(value()?),
            "--capture-video" => watch.capture = Some(PathBuf::from(value()?)),
            "--key-frame-at" => watch
                .key_frames_at
                .push(after_ms(&value()?, "--key-frame-at")?),
            "--layers-at" => watch.layers_at.push(layers_at(&value()?)?),
            "-h" | "--help" => return Ok(Command::Help),
            "--password" => {
                return Err(format!(
                    "the password comes from {PASSWORD_VAR}, never a flag"
                ));
            }
            other => return Err(format!("unknown flag {other:?}")),
        }
    }

    if pattern.is_some() && tone_hz.is_none() {
        return Err("--tone-pattern needs --tone".into());
    }
    if tone_hz.is_some() && mic.is_some() {
        return Err("--tone and --mic both name the microphone: give one of them".into());
    }
    if speaker.is_none() && (!gains.is_empty() || volume.is_some()) {
        return Err("--gain and --volume need --speaker".into());
    }
    if mic.is_none() && (processing_named || echo_reference.is_some()) {
        return Err("the microphone's processing flags need --mic".into());
    }
    if echo_reference == Some(EchoReference::Loopback) && speaker.is_none() {
        return Err(
            "--echo-reference loopback records the --speaker device: it needs --speaker".into(),
        );
    }
    if watch.kinds.is_empty()
        && (watch.capture.is_some()
            || !watch.key_frames_at.is_empty()
            || !watch.layers_at.is_empty())
    {
        return Err("--capture-video, --key-frame-at and --layers-at need --watch".into());
    }
    if watch.kinds.is_empty() && watch.decode_adapter.is_some() {
        return Err("--decode-adapter needs --watch".into());
    }
    let tone = tone_hz.map(|hz| Tone {
        hz,
        pattern: pattern.unwrap_or(TonePattern::Beeps),
    });

    Ok(Command::Join(Join {
        host: host.unwrap_or_else(|| DEFAULT_HOST.to_owned()),
        user: user.ok_or("--user is required")?,
        channel: channel.ok_or("--channel is required")?,
        stay,
        dump_opus,
        tone,
        mic,
        speaker,
        gains,
        volume,
        processing,
        echo_reference: echo_reference.unwrap_or_default(),
        voice_via,
        media_via,
        watch,
        sends,
    }))
}

fn parse_devices(args: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut args = args.peekable();
    let mut devices = Devices {
        watch: false,
        stay: None,
    };
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--watch" => devices.watch = true,
            "--for" => {
                let text = args.next().ok_or("--for needs a value")?;
                devices.stay = Some(seconds(&text, "--for")?);
            }
            "-h" | "--help" => return Ok(Command::Help),
            other => return Err(format!("unknown flag {other:?}")),
        }
    }
    Ok(Command::Devices(devices))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn join_takes_its_flags_in_any_order_and_defaults_the_host() {
        assert_eq!(
            parse(args("join --channel AFK --for 20 --user e2e-1")),
            Ok(Command::Join(Join {
                host: DEFAULT_HOST.into(),
                user: "e2e-1".into(),
                channel: "AFK".into(),
                stay: Some(Duration::from_secs(20)),
                dump_opus: None,
                tone: None,
                mic: None,
                speaker: None,
                gains: Vec::new(),
                volume: None,
                processing: Settings::default(),
                echo_reference: EchoReference::Own,
                voice_via: None,
                media_via: None,
                watch: WatchVideo::default(),
                sends: Sends::default(),
            }))
        );
        assert!(matches!(
            parse(args("join --user u --channel c --host 10.0.0.2:3000")),
            Ok(Command::Join(Join { host, stay: None, .. })) if host == "10.0.0.2:3000"
        ));
    }

    #[test]
    fn dumping_opus_is_off_unless_a_directory_is_named() {
        assert!(matches!(
            parse(args("join --user u --channel c")),
            Ok(Command::Join(Join {
                dump_opus: None,
                ..
            }))
        ));
        assert!(matches!(
            parse(args("join --user u --channel c --dump-opus /tmp/opus")),
            Ok(Command::Join(Join { dump_opus: Some(dir), .. })) if dir == std::path::Path::new("/tmp/opus")
        ));
        assert!(parse(args("join --user u --channel c --dump-opus")).is_err());
    }

    #[test]
    fn the_video_diagnostics_flags_parse_and_need_watch() {
        let Ok(Command::Join(join)) = parse(args(
            "join --user u --channel c --watch webcam --watch stream --watch webcam --capture-video /tmp/v \
             --key-frame-at 3000 --layers-at 2000:0 --layers-at 4000:2:1",
        )) else {
            panic!("the flags parse");
        };
        assert_eq!(
            join.watch,
            WatchVideo {
                receive: true,
                kinds: vec![SourceType::Webcam, SourceType::Stream],
                decode_adapter: None,
                capture: Some(PathBuf::from("/tmp/v")),
                key_frames_at: vec![Duration::from_secs(3)],
                layers_at: vec![
                    (
                        Duration::from_secs(2),
                        SinkLayers {
                            spatial: 0,
                            temporal: None
                        }
                    ),
                    (
                        Duration::from_secs(4),
                        SinkLayers {
                            spatial: 2,
                            temporal: Some(1)
                        }
                    ),
                ],
            }
        );
        for wrong in [
            "--watch mic",
            "--capture-video /tmp/v",
            "--watch webcam --layers-at 2000",
            "--watch webcam --layers-at 2000:1:2:3",
            "--watch webcam --key-frame-at soon",
        ] {
            assert!(
                parse(args(&format!("join --user u --channel c {wrong}"))).is_err(),
                "{wrong}"
            );
        }
    }

    #[test]
    fn the_decode_adapter_is_named_with_watch_only() {
        let named =
            join("join --user u --channel c --watch stream --decode-adapter nvidia").unwrap();
        assert_eq!(named.watch.decode_adapter.as_deref(), Some("nvidia"));
        let node =
            join("join --user u --channel c --decode-adapter /dev/dri/renderD129 --watch webcam")
                .unwrap();
        assert_eq!(
            node.watch.decode_adapter.as_deref(),
            Some("/dev/dri/renderD129")
        );
        assert_eq!(
            join("join --user u --channel c --watch webcam")
                .unwrap()
                .watch
                .decode_adapter,
            None
        );
        assert!(join("join --user u --channel c --decode-adapter 1").is_err());
        assert!(join("join --user u --channel c --watch webcam --decode-adapter").is_err());
    }

    #[test]
    fn the_microphone_processing_flags_set_the_chain_and_default_to_the_electron_clients() {
        let Ok(Command::Join(join)) = parse(args("join --user u --channel c --mic")) else {
            panic!("a plain --mic parses");
        };
        assert_eq!(join.processing, Settings::default());
        assert_eq!(join.echo_reference, EchoReference::Own);
        let Ok(Command::Join(join)) = parse(args(
            "join --user u --channel c --mic m --speaker s --echo-cancellation on --noise-suppression off \
             --gain-control on --gate on --gate-threshold 22.5 --mic-gain -6 --profile hifi --echo-reference loopback",
        )) else {
            panic!("every flag parses");
        };
        assert_eq!(
            join.processing,
            Settings {
                profile: Profile::HiFi,
                echo_cancellation: true,
                noise_suppression: false,
                standard_noise_suppression: false,
                gain_control: true,
                gate: true,
                gate_threshold: 22.5,
                mic_gain_db: -6.0,
            }
        );
        assert_eq!(join.echo_reference, EchoReference::Loopback);
        for wrong in [
            "join --user u --channel c --gate on",
            "join --user u --channel c --mic --echo-reference loopback",
            "join --user u --channel c --mic --gate yes",
            "join --user u --channel c --mic --gate-threshold 101",
            "join --user u --channel c --mic --mic-gain 40",
            "join --user u --channel c --mic --profile music",
            "join --user u --channel c --mic --speaker --echo-reference theirs",
        ] {
            assert!(parse(args(wrong)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_gate_threshold_is_the_apps_stored_level_and_anything_else_explains_the_unit() {
        let threshold = |value: &str| {
            join(&format!(
                "join --user u --channel c --mic --gate-threshold {value}"
            ))
            .map(|join| join.processing.gate_threshold)
        };
        assert_eq!(threshold("35"), Ok(35.0));
        assert_eq!(threshold("0"), Ok(0.0));
        assert_eq!(threshold("100"), Ok(100.0));
        // The figure the app shows (the level less 50, beside "dB") is refused, translated.
        let refused = threshold("-15").unwrap_err();
        assert!(
            refused.contains("0 to 100")
                && refused.contains("−60 dBFS")
                && refused.contains("not dBFS")
                && refused.contains("--gate-threshold 35"),
            "{refused}"
        );
        for wrong in ["-60", "101", "NaN", "inf", "loud"] {
            let refused = threshold(wrong).unwrap_err();
            assert!(
                refused.contains("the level the Electron app stores"),
                "{refused}"
            );
        }
        assert!(USAGE.contains("is --gate-threshold 35"));
    }

    #[test]
    fn a_tone_takes_an_optional_frequency_and_a_pattern_beeping_by_default() {
        let tone = |text: &str| match parse(args(text)) {
            Ok(Command::Join(join)) => Ok(join.tone),
            Ok(other) => panic!("{other:?}"),
            Err(error) => Err(error),
        };
        let beeps = |hz| Tone {
            hz,
            pattern: TonePattern::Beeps,
        };
        assert_eq!(tone("join --user u --channel c"), Ok(None));
        assert_eq!(
            tone("join --user u --channel c --tone"),
            Ok(Some(beeps(440.0)))
        );
        assert_eq!(
            tone("join --tone 1000 --user u --channel c"),
            Ok(Some(beeps(1000.0)))
        );
        assert_eq!(
            tone("join --user u --tone --channel c --tone-pattern steady"),
            Ok(Some(Tone {
                hz: 440.0,
                pattern: TonePattern::Steady
            }))
        );
        assert_eq!(
            tone("join --user u --channel c --tone-pattern beeps --tone 523.25"),
            Ok(Some(beeps(523.25)))
        );
        assert!(tone("join --user u --channel c --tone loud").is_err());
        assert!(tone("join --user u --channel c --tone 5").is_err());
        assert!(tone("join --user u --channel c --tone --tone-pattern").is_err());
        assert!(tone("join --user u --channel c --tone --tone-pattern chirp").is_err());
        assert!(tone("join --user u --channel c --tone-pattern steady").is_err());
    }

    #[test]
    fn a_missing_or_bad_value_is_refused() {
        assert!(parse(args("join --channel AFK")).is_err());
        assert!(parse(args("join --user u")).is_err());
        assert!(parse(args("join --user u --channel c --for 0")).is_err());
        assert!(parse(args("join --user u --channel c --for soon")).is_err());
        assert!(parse(args("join --user")).is_err());
        assert!(parse(args("leave")).is_err());
        assert!(parse(args("")).is_err());
    }

    #[test]
    fn the_password_is_never_a_flag() {
        let refused = parse(args("join --user u --channel c --password hunter2")).unwrap_err();
        assert!(refused.contains(PASSWORD_VAR));
        assert!(!refused.contains("hunter2"));
    }

    fn join(text: &str) -> Result<Join, String> {
        match parse(args(text)) {
            Ok(Command::Join(join)) => Ok(join),
            Ok(other) => panic!("{other:?}"),
            Err(error) => Err(error),
        }
    }

    #[test]
    fn mic_and_speaker_take_an_optional_device_and_default_to_the_default() {
        let both = join("join --user u --mic --speaker --channel c").unwrap();
        assert_eq!(both.mic.as_deref(), Some("default"));
        assert_eq!(both.speaker.as_deref(), Some("default"));
        let named = join("join --user u --channel c --mic 57 --speaker alsa_output.usb-x").unwrap();
        assert_eq!(named.mic.as_deref(), Some("57"));
        assert_eq!(named.speaker.as_deref(), Some("alsa_output.usb-x"));
        let last = join("join --user u --channel c --speaker").unwrap();
        assert_eq!((last.mic, last.speaker.as_deref()), (None, Some("default")));
        let plain = join("join --user u --channel c").unwrap();
        assert_eq!((plain.mic, plain.speaker), (None, None));
    }

    #[test]
    fn tone_and_mic_exclude_each_other() {
        let refused = join("join --user u --channel c --tone --mic").unwrap_err();
        assert!(
            refused.contains("--tone") && refused.contains("--mic"),
            "{refused}"
        );
        assert!(join("join --user u --channel c --mic default --tone 300").is_err());
    }

    #[test]
    fn gains_and_volume_are_0_to_2_and_need_a_speaker() {
        let joined = join(
            "join --user u --channel c --speaker --gain 378986376470724608=0.5 --gain 7=2 --volume 1.5",
        )
        .unwrap();
        assert_eq!(joined.gains, vec![(378_986_376_470_724_608, 0.5), (7, 2.0)]);
        assert_eq!(joined.volume, Some(1.5));
        assert!(join("join --user u --channel c --gain 7=1").is_err());
        assert!(join("join --user u --channel c --volume 1").is_err());
        assert!(join("join --user u --channel c --speaker --gain 7=2.5").is_err());
        assert!(join("join --user u --channel c --speaker --gain 7").is_err());
        assert!(join("join --user u --channel c --speaker --gain bob=1").is_err());
        assert!(join("join --user u --channel c --speaker --volume -1").is_err());
    }

    fn sends(text: &str) -> Result<Sends, String> {
        join(&format!("join --user u --channel c {text}")).map(|join| join.sends)
    }

    #[test]
    fn nothing_is_sent_beside_the_microphone_unless_it_is_asked_for() {
        let nothing = sends("").unwrap();
        assert_eq!(nothing, Sends::default());
        assert!(nothing.first().is_empty());
        assert!(!nothing.test_sources);
    }

    #[test]
    fn a_share_and_a_camera_are_started_with_the_settings_told_first() {
        let told = sends(
            "--share pattern:1920x1080@60 --share-sound tone --share-fps 30 --share-height 720 \
             --share-optimize detail --share-codec av1 --share-max-kbps 4000 --software-encode \
             --camera synthetic",
        )
        .unwrap()
        .first();
        let [
            CallCommand::SetVideo(video),
            CallCommand::StartShare(request),
            CallCommand::StartCamera,
        ] = &told[..]
        else {
            panic!("{told:?}");
        };
        assert_eq!(
            (video.share_max_bitrate_kbps, video.software_only),
            (4000, true)
        );
        assert_eq!(video.camera_device.as_deref(), Some("synthetic"));
        assert_eq!(
            *request,
            ShareRequest {
                target: ShareTarget::Source("test:pattern:1920x1080@60".into()),
                options: ShareOptions {
                    fps: 30,
                    height: 720,
                    optimize: Optimize::Detail,
                    codec: PreferredCodec::Av1,
                    sound: ShareSound::System,
                },
            }
        );
        let target = |text: &str| sends(&format!("--share {text}")).unwrap().request.target;
        assert_eq!(target("desktop"), ShareTarget::AskTheDesktop);
        assert_eq!(
            target("source:screen:10,20"),
            ShareTarget::Source("screen:10,20".into())
        );
        // The default camera is no setting; a flag after `--camera` is no camera.
        let plain = sends("--camera --control").unwrap();
        assert!(plain.camera && plain.control);
        assert_eq!(plain.video.camera_device, None);
        for wrong in [
            "--share",
            "--share window",
            "--share source:",
            "--share-fps 0",
            "--share-optimize speed",
            "--share-codec vp9",
            "--share-sound app:",
            "--share-max-kbps lots",
            "--at 5",
            "--at soon:leave",
            "--at 5:dance",
        ] {
            assert!(sends(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn words_become_commands_and_what_they_change_holds_for_the_next_start() {
        let mut sends = sends("--share pattern:1920x1080@60 --share-sound tone").unwrap();
        let mut say = |line: &str| {
            let told = sends.words(line)?;
            Ok::<_, String>(
                told.iter()
                    .map(|told| format!("{told:?}"))
                    .collect::<Vec<_>>(),
            )
        };
        for (line, command) in [
            ("pause-share on", "PauseShare(true)"),
            ("pause-share off", "PauseShare(false)"),
            ("stop-share", "StopShare"),
            ("stop-camera", "StopCamera"),
            (" start-camera ", "StartCamera"),
            ("pause-camera on", "PauseCamera(true)"),
            ("mute on", "SetMuted(true)"),
            (
                "switch-channel harness b2",
                "SwitchChannelNamed(\"harness b2\")",
            ),
            ("leave", "Leave"),
        ] {
            assert_eq!(say(line), Ok(vec![command.to_owned()]), "{line}");
        }
        let one = |told: Result<Vec<String>, String>| told.unwrap().remove(0);
        let software = one(say("software-encode on"));
        assert!(software.contains("software_only: true"), "{software}");
        let limited = one(say("max-kbps 2500"));
        assert!(
            limited.contains("share_max_bitrate_kbps: 2500")
                && limited.contains("software_only: true"),
            "{limited}"
        );
        let retuned = one(say("retune height=1440 fps=30 optimize=detail"));
        assert!(
            retuned.starts_with("RetuneShare(")
                && retuned.contains("fps: 30, height: 1440, optimize: Detail")
                && retuned.contains("sound: System"),
            "{retuned}"
        );
        // A change that does not read changes nothing.
        assert!(say("retune fps=15 height=tall").is_err());
        let started = one(say("start-share"));
        assert!(
            started.contains("test:pattern:1920x1080@60") && started.contains("fps: 30"),
            "{started}"
        );
        let other = one(say("start-share desktop"));
        assert!(other.contains("AskTheDesktop"), "{other}");
        let camera = say("start-camera synthetic").unwrap();
        assert!(camera[0].contains("camera_device: Some(\"synthetic\")"));
        assert_eq!(camera[1..], ["StartCamera"]);
        for wrong in [
            "",
            "dance",
            "pause-share",
            "pause-share maybe",
            "retune",
            "switch-channel",
        ] {
            assert!(say(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn devices_lists_and_watches() {
        assert_eq!(
            parse(args("devices")),
            Ok(Command::Devices(Devices {
                watch: false,
                stay: None
            }))
        );
        assert_eq!(
            parse(args("devices --watch --for 5")),
            Ok(Command::Devices(Devices {
                watch: true,
                stay: Some(Duration::from_secs(5))
            }))
        );
        assert!(parse(args("devices --loud")).is_err());
        assert!(parse(args("devices --for")).is_err());
    }

    #[test]
    fn the_voice_socket_can_be_sent_through_another_address_and_the_usage_does_not_say_so() {
        let routed = join("join --user u --channel c --voice-via 127.0.0.1:4443").unwrap();
        assert_eq!(routed.voice_via.as_deref(), Some("127.0.0.1:4443"));
        assert_eq!(join("join --user u --channel c").unwrap().voice_via, None);
        assert!(join("join --user u --channel c --voice-via").is_err());
        assert!(!USAGE.contains("--voice-via"));
    }

    #[test]
    fn the_media_can_be_sent_through_a_local_udp_address_and_the_usage_does_not_say_so() {
        let routed = join("join --user u --channel c --media-via 127.0.0.1:4444").unwrap();
        assert_eq!(routed.media_via, Some("127.0.0.1:4444".parse().unwrap()));
        assert_eq!(join("join --user u --channel c").unwrap().media_via, None);
        // A candidate's address is an IP: a name is refused.
        assert!(join("join --user u --channel c --media-via localhost:4444").is_err());
        assert!(join("join --user u --channel c --media-via").is_err());
        assert!(!USAGE.contains("--media-via"));
    }
}
