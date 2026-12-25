// The voice of a call in the sidecar (PROTOCOL.md, "Voice"): one process carries the microphone
// and the others' voices of one call, or the microphone alone for the settings (the preview).
//
// - `pylon_voice_audio::VoiceAudio` holds the devices, the microphone's chain on its own thread and
//   the speaker with its mixer; it is opened by the preview or the call and kept from one to the
//   other.
// - The microphone is sent by a `pylon_media::MicSession` on the call's send transport, fed by the
//   chain (`VoiceAudio::encoder_source`). After `set_profile` a second session waits on the new
//   transport until `start` moves the sending to it.
// - The others' microphones come from a `pylon_media::RecvSession` on the receive transport, one
//   sink each. Its packets go to the playout's thread, which owns the mixer's `Feeder`, collects
//   its reports every 20 ms and tells who talks.
//
// Every session and the audio tell what happens on channels of their own; a thread per channel
// moves it into the main loop (`Input::Voice`), so each request is handled, and answered, before
// anything the sessions tell is written. Requests come in here as names and fields; what they
// make the main loop write comes back as `Step`s.
//
// Keys are never logged, and no message or error carries one.

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pylon_media::{
    AudioSinkParams, CloseReason, Error, ICE_RESTART_LIMIT, IceRestartOutcome, MicEvent, MicOpus, MicParams, MicSession, MicStats, PlayedClocks, ReceivedAudio,
    RecvEvent, RecvParams, RecvSession, RecvStats, SenderReports, SinkE2ee, SinkId, SourceBinding,
};
use pylon_voice_audio::{
    AudioConfig, AudioEvent, Device, DeviceEntry, DeviceLists, DeviceState, DeviceWatch, Devices, EchoReference, Feeder, MicConfig, PlayoutConfig,
    PlayoutStats, Profile, Report, Settings, VoiceAudio, Way,
};
use serde_json::Value;

#[cfg(not(feature = "video"))]
use self::no_video::{AudioView, CallVideo, Pictures, VideoInput};
#[cfg(feature = "video")]
use crate::video::{AudioView, CallVideo, Pictures, VideoInput};
use crate::{
    Flags, Input,
    voice_protocol::{
        self as vp, AudioKind, CaptureStats, ChainSettings, ChainStats, DeviceName, DeviceOut, Message, MicOut, Opus, ReceiveOpened, ReceiveOut, SendOpened,
        SinkOut, SpeakerOut, Transport, VoiceStats,
    },
};

/// The playout's `Feeder` is collected this often: talking changes are decided every 40 ms.
const COLLECT_INTERVAL: Duration = Duration::from_millis(20);
const STATS_INTERVAL: Duration = Duration::from_secs(1);
/// A speaker figure older than this is from before a stall: none is said.
const LEAD_FRESH: Duration = Duration::from_millis(1500);
/// How long `open_voice` and `open_voice_preview` wait for a device that is opening, so that their
/// answer names it; one still opening then is named `null` and told by `mic_device` or
/// `speaker_device` once it opens.
const OPEN_WAIT: Duration = Duration::from_secs(1);
/// A `devices` request not answered by then is refused, so that its answer comes within 5 s.
const DEVICES_DEADLINE: Duration = Duration::from_millis(4_500);

/// What a request or an input makes the main loop write or do, in order.
#[derive(Debug)]
pub enum Step {
    Say(Box<Message>),
    /// An error that is not fatal, about one sink when `sink` says so.
    Refuse { message: String, sink: Option<u32> },
    Fatal(String),
    /// `closed` with the reason, then the exit status.
    Finish(&'static str, i32),
}

fn refuse(message: impl Into<String>) -> Vec<Step> {
    vec![Step::Refuse { message: message.into(), sink: None }]
}

fn say(message: Message) -> Vec<Step> {
    vec![Step::Say(Box::new(message))]
}

/// A refusal about sink `sink`.
fn refuse_sink(message: impl Into<String>, sink: Option<u32>) -> Vec<Step> {
    vec![Step::Refuse { message: message.into(), sink }]
}

/// The text of a refusal by the media engine: the reason itself, without `Display`'s heading for
/// parameters that do not fit.
pub fn refusal(error: &Error) -> String {
    match error {
        Error::InvalidParameters(message) => message.clone(),
        other => other.to_string(),
    }
}

/// The sink a request names, when it names one a sink could have: what its refusal is about.
fn named_sink(body: &Value) -> Option<u32> {
    body.get("sink").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).filter(|n| *n != 0)
}

/// What the voice's threads tell the main loop.
pub enum VoiceInput {
    Audio(AudioEvent),
    /// The audio's events ended: its threads are gone.
    AudioEnded,
    /// An event of the microphone session of that generation.
    Mic(u64, MicEvent),
    Recv(RecvEvent),
    /// A sender's talking changed.
    Talking { sender: u64, talking: bool },
    /// The playout's thread ended.
    PlayoutEnded,
    /// The stats are due; the ticker's generation.
    Tick(u64),
    /// The OS's device lists, at the watch's start and at each change.
    DeviceLists(DeviceLists),
    /// The device watch started, or why it did not.
    Watch(Result<DeviceWatch, String>),
    /// The `devices` requests read by then are due.
    DevicesDue(Instant),
    /// What a video sink's decoding told.
    #[cfg_attr(not(feature = "video"), allow(dead_code))]
    Video(VideoInput),
}

/// Whether a sidecar's pictures can be handed out on this machine.
#[cfg(feature = "video")]
fn pictures_out(pictures: &Pictures) -> bool {
    pictures.hello.surfaces
}

#[cfg(not(feature = "video"))]
fn pictures_out(_pictures: &Pictures) -> bool {
    false
}

#[cfg(feature = "video")]
fn new_call_video(pictures: Pictures, played: PlayedClocks, reports: SenderReports, main: Sender<Input>) -> CallVideo {
    CallVideo::new(pictures, played, reports, main)
}

#[cfg(not(feature = "video"))]
fn new_call_video(_pictures: Pictures, _played: PlayedClocks, _reports: SenderReports, _main: Sender<Input>) -> CallVideo {
    CallVideo
}

/// A build without received pictures: `hello` says no `video`, so no call has any and none of
/// this is ever made; it has the pictures' names so that the voice reads the same either way.
#[cfg(not(feature = "video"))]
#[allow(dead_code)]
mod no_video {
    use pylon_media::{RecvSession, RecvStats, SinkId, VideoSinkFailure};

    use crate::voice_protocol::{AddVideoSink, AudioKind, FailPart, Message, VideoSinkOut};

    #[derive(Clone)]
    pub struct Pictures;
    pub struct VideoInput;
    pub struct CallVideo;

    pub struct AudioView<'a> {
        pub id: SinkId,
        pub client: u64,
        pub kind: AudioKind,
        pub stream_key: Option<&'a str>,
    }

    const NONE: &str = "this call receives no video";

    impl CallVideo {
        pub fn has(&self, _sink: u32) -> bool {
            false
        }
        pub fn holds(&self, _id: SinkId) -> bool {
            false
        }
        pub fn add(&mut self, _recv: &mut RecvSession, _add: AddVideoSink, _encrypted: bool, _audio: &[AudioView<'_>]) -> Result<(), String> {
            Err(NONE.into())
        }
        pub fn remove(&mut self, _recv: &mut RecvSession, _sink: u32) -> bool {
            false
        }
        pub fn input(&mut self, _recv: &mut RecvSession, _received: Option<&RecvStats>, _input: VideoInput) -> Option<Message> {
            None
        }
        pub fn receive_failed(&mut self, _recv: &mut RecvSession, _received: Option<&RecvStats>, _id: SinkId, _reason: VideoSinkFailure, _message: String) -> Option<Message> {
            None
        }
        pub fn refollow(&mut self, _audio: &[AudioView<'_>]) {}
        pub fn test_fail(&self, sink: u64, _part: FailPart) -> Result<(), String> {
            Err(format!("sink {sink} is not a video sink"))
        }
        pub fn received(&mut self, _stats: &RecvStats) {}
        pub fn rows(&mut self, _received: Option<&RecvStats>) -> Vec<VideoSinkOut> {
            Vec::new()
        }
        pub fn close(&mut self, _recv: &mut RecvSession) {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Idle,
    Preview,
    Call,
}

/// What goes to the playout's thread.
enum PlayoutInput {
    Packet(ReceivedAudio),
    Add { sink: u64, sender: u64, kind: AudioKind, gain: f32, muted: bool },
    Remove(u64),
    Sender { sender: u64, gain: Option<f32>, muted: Option<bool> },
    /// One stream's sound's own volume and mute.
    SinkAudio { sink: u64, gain: Option<f32>, muted: Option<bool> },
    Bus { gain: f32, ramp: Duration },
    Output { volume: f32, deafened: bool },
    Stop,
}

/// What the playout's thread last collected.
#[derive(Default)]
struct Figures {
    /// By the receiving session's sink id.
    streams: HashMap<u64, PlayoutStats>,
    /// The mean lead over the callback's last second, when it was told.
    lead: Option<(f64, Instant)>,
    /// Every stream's underruns since the playback began, removed ones included.
    underruns: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The playout's thread, which owns the `Feeder`.
struct Playout {
    commands: Sender<PlayoutInput>,
    thread: Option<JoinHandle<()>>,
    figures: Arc<Mutex<Figures>>,
}

impl Playout {
    fn start(feeder: Feeder, main: Sender<Input>) -> Result<Playout, String> {
        let (commands, input) = mpsc::channel();
        let figures = Arc::new(Mutex::new(Figures::default()));
        let thread = {
            let figures = figures.clone();
            std::thread::Builder::new()
                .name("pylon-media-host playout".into())
                .spawn(move || {
                    run_playout(feeder, &input, &figures, &main);
                    let _ = main.send(Input::Voice(VoiceInput::PlayoutEnded));
                })
                .map_err(|e| format!("playout thread: {e}"))?
        };
        Ok(Playout { commands, thread: Some(thread), figures })
    }

    fn send(&self, input: PlayoutInput) {
        let _ = self.commands.send(input);
    }

    /// Moves a receiving session's packets to the playout's thread, on a thread of its own.
    fn take_packets(&self, packets: Receiver<ReceivedAudio>) {
        let commands = self.commands.clone();
        let spawned = std::thread::Builder::new().name("pylon-media-host packets".into()).spawn(move || {
            for packet in packets {
                if commands.send(PlayoutInput::Packet(packet)).is_err() {
                    return;
                }
            }
        });
        if let Err(error) = spawned {
            tracing::error!(%error, "no thread for the received packets");
        }
    }

    fn stop(&mut self) {
        self.send(PlayoutInput::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_playout(mut feeder: Feeder, input: &Receiver<PlayoutInput>, figures: &Mutex<Figures>, main: &Sender<Input>) {
    let mut live = BTreeSet::new();
    let mut next = Instant::now() + COLLECT_INTERVAL;
    loop {
        match input.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(PlayoutInput::Packet(packet)) => {
                // A sink removed: its stragglers are not played.
                if live.contains(&packet.sink.0) {
                    feeder.packet(&packet);
                }
            }
            Ok(PlayoutInput::Add { sink, sender, kind, gain, muted }) => {
                live.insert(sink);
                let added = match kind {
                    AudioKind::Microphone => feeder.add_with(sink, sender, gain, muted),
                    AudioKind::StreamAudio => feeder.add_stream_audio(sink, sender, gain, muted),
                };
                if let Err(error) = added {
                    tracing::warn!(sink, "the sink is not played: {error}");
                }
            }
            Ok(PlayoutInput::SinkAudio { sink, gain, muted }) => {
                if let Some(gain) = gain {
                    feeder.set_gain(sink, gain);
                }
                if let Some(muted) = muted {
                    feeder.set_muted(sink, muted);
                }
            }
            Ok(PlayoutInput::Bus { gain, ramp }) => feeder.set_stream_bus(gain, ramp),
            Ok(PlayoutInput::Remove(sink)) => {
                live.remove(&sink);
                feeder.remove(sink);
                lock(figures).streams.remove(&sink);
            }
            Ok(PlayoutInput::Sender { sender, gain, muted }) => {
                feeder.set_sender(sender, gain, muted);
            }
            Ok(PlayoutInput::Output { volume, deafened }) => feeder.set_output(volume, deafened),
            Ok(PlayoutInput::Stop) | Err(RecvTimeoutError::Disconnected) => {
                feeder.end_session();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        if now < next {
            continue;
        }
        next = (next + COLLECT_INTERVAL).max(now);
        for report in feeder.collect() {
            match report {
                Report::Talking { sender, talking } => {
                    let _ = main.send(Input::Voice(VoiceInput::Talking { sender, talking }));
                }
                Report::Stream { sink, stats } => {
                    if live.contains(&sink) {
                        lock(figures).streams.insert(sink, stats);
                    }
                }
                Report::Callback(counts) => {
                    lock(figures).lead = (counts.pulls > 0).then_some((counts.mean_lead_ms, now));
                }
            }
        }
        lock(figures).underruns = feeder.underruns();
    }
}

/// Sends `Tick` once a second from its start, until stopped.
struct Ticker {
    stop: Arc<AtomicBool>,
}

impl Ticker {
    fn start(main: Sender<Input>, generation: u64) -> Ticker {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let spawned = std::thread::Builder::new().name("pylon-media-host stats".into()).spawn(move || {
            let mut next = Instant::now() + STATS_INTERVAL;
            loop {
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                if stopped.load(Ordering::Acquire) || main.send(Input::Voice(VoiceInput::Tick(generation))).is_err() {
                    return;
                }
                next = (next + STATS_INTERVAL).max(Instant::now());
            }
        });
        if let Err(error) = spawned {
            tracing::error!(%error, "no thread for the stats");
        }
        Ticker { stop }
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The audio of the preview or the call.
struct Sound {
    audio: VoiceAudio,
    playout: Playout,
    /// What each stream plays now, written by the output's callback, and the holds of streams' sound.
    clocks: PlayedClocks,
    settings: Settings,
    reference: EchoReference,
    /// The devices as the host chose them, `"default"` or an id.
    input: String,
    output: String,
    monitor: bool,
    opened_at: Instant,
    ticker: Ticker,
    /// Per side (input, output): the device an answer named open, whose open is not told again.
    announced: [Option<String>; 2],
    overruns: u64,
    reopens: u64,
    erle_db: Option<f32>,
    drift_ppm: Option<f32>,
    /// The playout's underruns when the output last opened.
    underruns_at_open: u64,
}

/// One microphone session.
struct MicSlot {
    session: MicSession,
    generation: u64,
    opus: Opus,
    opened_at: Instant,
    stats: Option<MicStats>,
}

impl MicSlot {
    fn new(session: MicSession, generation: u64, opus: Opus) -> MicSlot {
        MicSlot { session, generation, opus, opened_at: Instant::now(), stats: None }
    }

    /// Its counters as it last reported them, or before its first report the ones it starts
    /// with.
    fn stats(&self) -> MicStats {
        self.stats.clone().unwrap_or_else(|| MicStats {
            ms_since_open: self.opened_at.elapsed().as_millis() as u64,
            encoder_bitrate_bps: mic_opus(self.opus).bitrate,
            ..MicStats::default()
        })
    }
}

/// One remote microphone or stream's sound.
struct SinkEntry {
    sink: u32,
    id: SinkId,
    client: u64,
    kind: AudioKind,
    stream_key: Option<String>,
}

/// The numbers a sink of either kind holds of the receive transport, which no other sink may have.
struct Claim {
    sink: u32,
    mid: Option<String>,
    ssrcs: Vec<u64>,
}

impl Claim {
    /// What a consumer's RTP parameters hold: its mid, its SSRC and its RTX SSRC, as far as they say them.
    fn of(sink: u32, rtp_parameters: &Value) -> Claim {
        let encoding = &rtp_parameters["encodings"][0];
        Claim { sink, mid: rtp_parameters["mid"].as_str().map(str::to_owned), ssrcs: [encoding["ssrc"].as_u64(), encoding["rtx"]["ssrc"].as_u64()].into_iter().flatten().collect() }
    }

    fn clashes(&self, other: &Claim) -> bool {
        (self.mid.is_some() && self.mid == other.mid) || self.ssrcs.iter().any(|ssrc| other.ssrcs.contains(ssrc))
    }

    /// The refusal of `name` for a clash with `other`.
    fn refusal(&self, name: &str, other: &Claim) -> String {
        let ssrcs: Vec<String> = self.ssrcs.iter().map(u64::to_string).collect();
        let ssrcs = if ssrcs.is_empty() { "-".to_string() } else { ssrcs.join(" or ") };
        format!("{name}: sink {} has mid {} or SSRC {ssrcs} already", other.sink, self.mid.as_deref().unwrap_or("-"))
    }
}

/// The call's sessions.
struct Call {
    router_rtp_capabilities: Value,
    encrypted: bool,
    /// The session sending, or to send at `start`.
    mic: MicSlot,
    /// The session `set_profile` opened, until `start`.
    waiting: Option<MicSlot>,
    started: bool,
    /// A send transport of the call has connected: its counters are said from then on.
    send_connected: bool,
    recv: RecvSession,
    recv_opened_at: Instant,
    recv_connected: bool,
    recv_stats: Option<RecvStats>,
    sinks: Vec<SinkEntry>,
    /// The call's pictures, in a call opened with `"video": true`.
    video: Option<CallVideo>,
    /// The capture times the receive session's sinks' sender reports give.
    reports: SenderReports,
    /// The keys held, by sender and epoch, for `recv_key_remove`. Never the keys themselves.
    keys: BTreeSet<(u64, u8)>,
    /// What each sink added and not removed holds of the transport.
    claims: Vec<Claim>,
    muted: bool,
    volume: f32,
    deafened: bool,
}

impl Call {
    /// Whether sink `sink` is added and not removed, as an audio or a video sink.
    fn has(&self, sink: u32) -> bool {
        self.sinks.iter().any(|entry| entry.sink == sink) || self.video.as_ref().is_some_and(|video| video.has(sink))
    }

    /// Tells the pictures what they follow, from the audio sinks now.
    fn refollow(&mut self) {
        let Some(video) = self.video.as_mut() else {
            return;
        };
        let audio: Vec<AudioView<'_>> =
            self.sinks.iter().map(|entry| AudioView { id: entry.id, client: entry.client, kind: entry.kind, stream_key: entry.stream_key.as_deref() }).collect();
        video.refollow(&audio);
    }
}

/// The OS's device lists for `devices`.
#[derive(Default)]
struct Lists {
    watch: Option<DeviceWatch>,
    starting: bool,
    /// When each `devices` request not answered yet was read, oldest first.
    pending: VecDeque<Instant>,
    last: Option<DeviceLists>,
}

/// The voice of this process.
pub struct Voice {
    flags: Flags,
    main: Sender<Input>,
    devices: Devices,
    stage: Stage,
    sound: Option<Sound>,
    call: Option<Call>,
    lists: Lists,
    next_generation: u64,
    ticks: u64,
    closing: bool,
    /// Where a call's pictures go, in a sidecar that hands them out here (`hello.video`).
    pictures: Option<Pictures>,
    /// Test-only opener for the call's GPU device.
    #[cfg(all(test, feature = "video"))]
    pub open_device: Option<crate::video::DeviceOpener>,
}

fn mic_opus(opus: Opus) -> MicOpus {
    match opus {
        Opus::Speech => MicOpus::SPEECH,
        Opus::Hifi => MicOpus::HIFI,
    }
}

fn profile(opus: Opus) -> Profile {
    match opus {
        Opus::Speech => Profile::Speech,
        Opus::Hifi => Profile::HiFi,
    }
}

fn channels(opus: Opus) -> u16 {
    match opus {
        Opus::Speech => 1,
        Opus::Hifi => 2,
    }
}

fn reference(reference: vp::EchoReference) -> EchoReference {
    match reference {
        vp::EchoReference::Own => EchoReference::Own,
        vp::EchoReference::Loopback => EchoReference::Loopback,
    }
}

fn noise_suppression(choice: vp::NoiseSuppression) -> pylon_voice_audio::NoiseSuppression {
    match choice {
        vp::NoiseSuppression::Off => pylon_voice_audio::NoiseSuppression::Off,
        vp::NoiseSuppression::Rnnoise => pylon_voice_audio::NoiseSuppression::Rnnoise,
        vp::NoiseSuppression::Standard => pylon_voice_audio::NoiseSuppression::Standard,
    }
}

/// The chain's settings for `settings` under `opus`.
fn chain_settings(settings: &ChainSettings, opus: Opus) -> Settings {
    let mut chain = Settings {
        profile: profile(opus),
        echo_cancellation: settings.echo_cancellation,
        gain_control: settings.gain_control,
        gate: settings.gate,
        gate_threshold: settings.gate_threshold,
        ..Settings::default()
    };
    chain.set_noise_suppression(noise_suppression(settings.noise_suppression));
    chain
}

/// `"default"` or a device id.
fn device(choice: &str) -> Device {
    if choice == "default" { Device::Default } else { Device::Id(choice.to_owned()) }
}

fn device_out(lists: &DeviceLists) -> (Vec<DeviceOut>, Vec<DeviceOut>) {
    let out = |list: &[DeviceEntry]| list.iter().map(|d| DeviceOut { id: d.id.clone(), name: d.name.clone(), default: d.default }).collect();
    (out(&lists.inputs), out(&lists.outputs))
}

fn dbfs(value: f32) -> Option<f32> {
    value.is_finite().then_some(value)
}

/// Moves a session's events into the main loop. Events that end without `Closed` mean the
/// session's thread is gone, which ends it as an error.
fn forward<E: Send + 'static>(events: Receiver<E>, main: Sender<Input>, name: &str, wrap: impl Fn(E) -> Input + Send + 'static, closed: fn(&E) -> bool, gone: impl FnOnce() -> Vec<E> + Send + 'static) {
    let spawned = std::thread::Builder::new().name(format!("pylon-media-host {name}")).spawn(move || {
        for event in events {
            let last = closed(&event);
            if main.send(wrap(event)).is_err() || last {
                return;
            }
        }
        for event in gone() {
            let _ = main.send(wrap(event));
        }
    });
    if let Err(error) = spawned {
        tracing::error!(%error, name, "no thread for the events");
    }
}

fn forward_mic(events: Receiver<MicEvent>, main: Sender<Input>, generation: u64) {
    forward(
        events,
        main,
        "microphone events",
        move |event| Input::Voice(VoiceInput::Mic(generation, event)),
        |event| matches!(event, MicEvent::Closed(_)),
        || vec![MicEvent::Error { message: "the microphone session's thread ended without closing".into(), fatal: true }, MicEvent::Closed(CloseReason::Error)],
    );
}

fn forward_recv(events: Receiver<RecvEvent>, main: Sender<Input>) {
    forward(
        events,
        main,
        "receive events",
        |event| Input::Voice(VoiceInput::Recv(event)),
        |event| matches!(event, RecvEvent::Closed(_)),
        || vec![RecvEvent::Error { message: "the receive session's thread ended without closing".into(), fatal: true }, RecvEvent::Closed(CloseReason::Error)],
    );
}

fn forward_audio(events: Receiver<AudioEvent>, main: Sender<Input>) {
    let spawned = std::thread::Builder::new().name("pylon-media-host audio events".into()).spawn(move || {
        for event in events {
            if main.send(Input::Voice(VoiceInput::Audio(event))).is_err() {
                return;
            }
        }
        let _ = main.send(Input::Voice(VoiceInput::AudioEnded));
    });
    if let Err(error) = spawned {
        tracing::error!(%error, "no thread for the audio's events");
    }
}

impl Voice {
    pub fn new(flags: Flags, main: Sender<Input>) -> Voice {
        Voice {
            flags,
            main,
            // Under the test hooks every device is made up and nothing of the OS's audio is opened.
            devices: if flags.test_hooks { Devices::Test } else { Devices::Os },
            stage: Stage::Idle,
            sound: None,
            call: None,
            lists: Lists::default(),
            next_generation: 0,
            ticks: 0,
            closing: false,
            pictures: None,
            #[cfg(all(test, feature = "video"))]
            open_device: None,
        }
    }

    /// What `hello` said of pictures: from then on a call may receive them.
    #[cfg_attr(not(feature = "video"), allow(dead_code))]
    pub fn set_pictures(&mut self, pictures: Option<Pictures>) {
        self.pictures = pictures;
    }

    /// Whether `open_voice` or `open_voice_preview` made this a voice process.
    pub fn is_open(&self) -> bool {
        self.stage != Stage::Idle
    }

    /// A voice request, its kind already allowed in this process.
    pub fn request(&mut self, name: &str, body: Value) -> Vec<Step> {
        if name == "test_fail_video" && !self.flags.test_hooks {
            return refuse("test_fail_video is refused without --test-hooks");
        }
        match (name, self.stage) {
            ("open_voice", Stage::Call) => return refuse("open_voice: already open"),
            ("open_voice", _) => return self.open_voice(body),
            ("open_voice_preview", Stage::Preview) => return refuse("open_voice_preview: already open"),
            ("open_voice_preview", Stage::Call) => return refuse("open_voice_preview: a call is open"),
            ("open_voice_preview", Stage::Idle) => return self.open_preview(body),
            ("devices", _) => return self.devices(),
            ("set_mic" | "set_devices" | "set_monitor", Stage::Idle) => return refuse(format!("{name} before voice_opened")),
            ("set_mic", _) => return self.set_mic(body),
            ("set_devices", _) => return self.set_devices(body),
            ("set_monitor", _) => return self.set_monitor(body),
            (_, Stage::Idle | Stage::Preview) => return refuse(format!("{name} before voice_opened")),
            _ => {}
        }
        match name {
            "set_muted" => self.set_muted(body),
            "set_profile" => self.set_profile(body),
            "add_sink" => self.add_sink(body),
            "add_video_sink" => self.add_video_sink(body),
            "remove_sink" => self.remove_sink(body),
            "set_stream" => self.set_stream(body),
            "set_sink_audio" => self.set_sink_audio(body),
            "set_stream_bus" => self.set_stream_bus(body),
            "test_fail_video" => self.test_fail_video(body),
            "set_output" => self.set_output(body),
            "recv_key" => self.recv_key(body),
            "recv_key_remove" => self.recv_key_remove(body),
            "restart_ice" => self.restart_ice(body),
            _ => refuse(format!("{name}: not a voice request")),
        }
    }

    /// `start` in a voice process.
    pub fn start(&mut self) -> Vec<Step> {
        let (Some(call), Some(sound)) = (self.call.as_mut(), self.sound.as_mut()) else {
            return refuse("start before voice_opened");
        };
        if let Some(mut next) = call.waiting.take() {
            // The profile change: the input follows the new profile's channels (reopened when
            // they differ), the chain feeds the new session from its next block, the old one goes.
            let wanted = profile(next.opus);
            if sound.settings.profile != wanted {
                sound.settings.profile = wanted;
                sound.audio.set_settings(sound.settings);
            }
            let started = sound.audio.encoder_source(channels(next.opus)).and_then(|source| next.session.start(Box::new(source)).map_err(|e| e.to_string()));
            if let Err(error) = started {
                call.waiting = Some(next);
                return refuse(format!("start: {error}"));
            }
            let mut old = std::mem::replace(&mut call.mic, next);
            old.session.close();
            call.started = true;
            tracing::info!(opus = call.mic.opus.name(), "the microphone sends on the new session");
            return Vec::new();
        }
        if call.started {
            return refuse("start: already started");
        }
        let started = sound.audio.encoder_source(channels(call.mic.opus)).and_then(|source| call.mic.session.start(Box::new(source)).map_err(|e| e.to_string()));
        match started {
            Ok(()) => {
                call.started = true;
                Vec::new()
            }
            Err(error) => refuse(format!("start: {error}")),
        }
    }

    /// `key` in a voice process: our own sending key, for every microphone session.
    pub fn key(&mut self, key: &crate::protocol::Key) -> Vec<Step> {
        let Some(call) = self.call.as_mut() else {
            return refuse("key before voice_opened");
        };
        if !call.encrypted {
            return refuse("key: the call was opened without e2ee");
        }
        let bytes = match crate::protocol::decode_key(&key.key) {
            Ok(bytes) => bytes,
            Err(error) => return refuse(format!("key: {error}")),
        };
        for slot in std::iter::once(&call.mic).chain(call.waiting.as_ref()) {
            if let Err(error) = slot.session.set_key(key.format, key.epoch, bytes) {
                return refuse(format!("key: {error}"));
            }
        }
        Vec::new()
    }

    // ─── Opening ─────────────────────────────────────────────────

    /// Starts the playout and the forwarding of `sound`'s events.
    /// `chosen`: the input and output as the host chose them.
    fn sound(&self, (audio, feeder, events): (VoiceAudio, Feeder, Receiver<AudioEvent>), settings: Settings, reference: EchoReference, chosen: (String, String)) -> Result<Sound, String> {
        let (input, output) = chosen;
        let clocks = feeder.played_clocks();
        let playout = Playout::start(feeder, self.main.clone())?;
        forward_audio(events, self.main.clone());
        Ok(Sound {
            audio,
            playout,
            clocks,
            settings,
            reference,
            input,
            output,
            monitor: false,
            opened_at: Instant::now(),
            ticker: Ticker::start(self.main.clone(), self.ticks),
            announced: [None, None],
            overruns: 0,
            reopens: 0,
            erle_db: None,
            drift_ppm: None,
            underruns_at_open: 0,
        })
    }

    /// A device as `devices` names it: by the audio's own list, else by the lists `devices` last
    /// read. The OS is not asked here, which may take seconds.
    fn named(&self, entry: Option<DeviceEntry>, way: Way) -> Option<DeviceName> {
        let entry = entry?;
        if !entry.name.is_empty() {
            return Some(DeviceName { id: entry.id, name: entry.name });
        }
        let lists = match self.devices {
            Devices::Test => Some(pylon_voice_audio::test_device_lists()),
            Devices::Os => self.lists.last.clone(),
        };
        let name = lists
            .and_then(|lists| {
                let list = if way == Way::Input { lists.inputs } else { lists.outputs };
                list.into_iter().find(|d| d.id == entry.id).map(|d| d.name)
            })
            .unwrap_or_default();
        Some(DeviceName { id: entry.id, name })
    }

    fn open_preview(&mut self, body: Value) -> Vec<Step> {
        let open = match vp::open_preview(body) {
            Ok(open) => open,
            Err(error) => return vec![Step::Fatal(format!("open_voice_preview: {error}"))],
        };
        let settings = chain_settings(&open.settings, open.opus);
        let reference = reference(open.settings.echo_reference);
        let config = AudioConfig {
            input: Some(MicConfig { device: device(&open.input), settings, reference, muted: false }),
            output: device(&open.output),
            open_output: open.monitor,
            playout: PlayoutConfig::default(),
            volume: 1.0,
            gains: HashMap::new(),
            fallback_to_default: true,
        };
        let opened = match VoiceAudio::open_in_background(config, self.devices) {
            Ok(opened) => opened,
            Err(error) => return vec![Step::Fatal(format!("open_voice_preview: {error}"))],
        };
        let audio = &opened.0;
        if open.monitor {
            audio.set_monitor(true);
        }
        wait_for_opens(audio);
        let input = self.named(audio.input_device(), Way::Input);
        let output = if open.monitor { self.named(audio.output_device(), Way::Output) } else { None };
        let mut sound = match self.sound(opened, settings, reference, (open.input, open.output)) {
            Ok(sound) => sound,
            Err(error) => return vec![Step::Fatal(format!("open_voice_preview: {error}"))],
        };
        sound.monitor = open.monitor;
        sound.announced = [input.as_ref().map(|d| d.id.clone()), output.as_ref().map(|d| d.id.clone())];
        self.sound = Some(sound);
        self.stage = Stage::Preview;
        tracing::info!(opus = open.opus.name(), monitor = open.monitor, "voice preview open");
        say(Message::VoicePreviewOpened { input, output })
    }

    fn open_voice(&mut self, body: Value) -> Vec<Step> {
        let fatal = |error: String| vec![Step::Fatal(format!("open_voice: {error}"))];
        let open = match vp::open_voice(body) {
            Ok(open) => open,
            Err(error) => return fatal(error),
        };
        if open.e2ee.is_none() && !self.flags.insecure_plain {
            return fatal("e2ee null is refused without --insecure-plain".into());
        }
        // Pictures only from a sidecar that hands them out here, on a machine where it can.
        let pictures = match (open.video, &self.pictures) {
            (false, _) => None,
            (true, None) => return fatal("this sidecar receives no video".into()),
            (true, Some(pictures)) if !pictures_out(pictures) => return fatal("no picture can be handed out on this machine".into()),
            (true, Some(pictures)) => Some(pictures.clone()),
        };
        let encrypted = open.e2ee.is_some();
        let (mic, mic_opened, mic_events) = match MicSession::open(MicParams {
            router_rtp_capabilities: open.router_rtp_capabilities.clone(),
            transport: open.send_transport,
            e2ee: open.e2ee.map(|e2ee| e2ee.0),
            opus: mic_opus(open.opus),
        }) {
            Ok(opened) => opened,
            Err(error) => return fatal(format!("send: {error}")),
        };
        let (recv, recv_opened, recv_events, packets) = match RecvSession::open(RecvParams {
            router_rtp_capabilities: open.router_rtp_capabilities.clone(),
            transport: open.receive_transport,
            e2ee: encrypted,
            video: open.video,
        }) {
            Ok(opened) => opened,
            Err(error) => return fatal(format!("receive: {error}")),
        };
        let settings = chain_settings(&open.settings, open.opus);
        let echo = reference(open.settings.echo_reference);

        // The preview's audio goes on into the call; without one it opens now.
        let took_over = self.sound.is_some();
        if let Some(sound) = self.sound.as_mut() {
            sound.audio.set_monitor(false);
            sound.monitor = false;
            sound.audio.set_muted(open.muted);
            sound.settings = settings;
            sound.audio.set_settings(settings);
            sound.reference = echo;
            sound.audio.set_echo_reference(echo);
            if sound.input != open.input {
                sound.audio.set_input_device(device(&open.input));
                sound.input = open.input.clone();
            }
            if sound.output != open.output {
                sound.audio.set_output_device(device(&open.output));
                sound.output = open.output.clone();
            }
            sound.audio.open_output();
        } else {
            let config = AudioConfig {
                input: Some(MicConfig { device: device(&open.input), settings, reference: echo, muted: open.muted }),
                output: device(&open.output),
                open_output: true,
                playout: PlayoutConfig::default(),
                volume: open.volume,
                gains: HashMap::new(),
                fallback_to_default: true,
            };
            let opened = match VoiceAudio::open_in_background(config, self.devices) {
                Ok(opened) => opened,
                Err(error) => return fatal(error),
            };
            match self.sound(opened, settings, echo, (open.input.clone(), open.output.clone())) {
                Ok(sound) => self.sound = Some(sound),
                Err(error) => return fatal(error),
            }
        }
        let generation = self.next_generation;
        self.next_generation += 1;
        self.ticks += 1;
        let ticks = self.ticks;
        let main = self.main.clone();
        let Some(sound) = self.sound.as_mut() else {
            return fatal("no audio".into());
        };
        sound.playout.send(PlayoutInput::Output { volume: open.volume, deafened: open.deafened });
        sound.playout.take_packets(packets);
        forward_mic(mic_events, main.clone(), generation);
        forward_recv(recv_events, main.clone());
        // A device opens (or the preview reopens it) on a thread of the audio's.
        wait_for_opens(&sound.audio);
        // The stats from now on, counted from this open.
        sound.ticker.stop();
        sound.ticker = Ticker::start(main, ticks);
        sound.opened_at = Instant::now();
        let (input_entry, output_entry) = (sound.audio.input_device(), sound.audio.output_device());
        let input = self.named(input_entry, Way::Input);
        let output = self.named(output_entry, Way::Output);
        if let Some(sound) = self.sound.as_mut() {
            sound.announced = [input.as_ref().map(|d| d.id.clone()), output.as_ref().map(|d| d.id.clone())];
        }
        let reports = recv.sender_reports();
        #[cfg(all(test, feature = "video"))]
        let mut video = match (pictures, self.sound.as_ref()) {
            (Some(pictures), Some(sound)) => Some(new_call_video(pictures, sound.clocks.clone(), reports.clone(), self.main.clone())),
            _ => None,
        };
        #[cfg(not(all(test, feature = "video")))]
        let video = match (pictures, self.sound.as_ref()) {
            (Some(pictures), Some(sound)) => Some(new_call_video(pictures, sound.clocks.clone(), reports.clone(), self.main.clone())),
            _ => None,
        };
        #[cfg(all(test, feature = "video"))]
        if let (Some(video), Some(open)) = (video.as_mut(), self.open_device.clone()) {
            video.set_device_opener(open);
        }
        self.call = Some(Call {
            router_rtp_capabilities: open.router_rtp_capabilities,
            encrypted,
            mic: MicSlot::new(mic, generation, open.opus),
            waiting: None,
            started: false,
            send_connected: false,
            recv,
            recv_opened_at: Instant::now(),
            recv_connected: false,
            recv_stats: None,
            sinks: Vec::new(),
            video,
            reports,
            keys: BTreeSet::new(),
            claims: Vec::new(),
            muted: open.muted,
            volume: open.volume,
            deafened: open.deafened,
        });
        self.stage = Stage::Call;
        tracing::info!(opus = open.opus.name(), encrypted, took_over, muted = open.muted, deafened = open.deafened, video = open.video, "voice open");
        say(Message::VoiceOpened {
            send: SendOpened { dtls_parameters: mic_opened.dtls_parameters, rtp_parameters: mic_opened.rtp_parameters },
            receive: ReceiveOpened { dtls_parameters: recv_opened.dtls_parameters },
            input,
            output,
        })
    }

    // ─── Preview and call ────────────────────────────────────────

    fn devices(&mut self) -> Vec<Step> {
        if self.devices == Devices::Test {
            let (inputs, outputs) = device_out(&pylon_voice_audio::test_device_lists());
            return say(Message::Devices { inputs, outputs });
        }
        // The watch tells its first lists before it has started: they are the lists now.
        if (self.lists.watch.is_some() || self.lists.starting)
            && let Some(lists) = &self.lists.last
        {
            let (inputs, outputs) = device_out(lists);
            return say(Message::Devices { inputs, outputs });
        }
        let asked = Instant::now();
        self.lists.pending.push_back(asked);
        // Refused once due, if the lists have not come by then.
        let main = self.main.clone();
        let timer = std::thread::Builder::new().name("pylon-media-host devices deadline".into()).spawn(move || {
            std::thread::sleep(DEVICES_DEADLINE);
            let _ = main.send(Input::Voice(VoiceInput::DevicesDue(asked)));
        });
        if let Err(error) = timer {
            tracing::warn!(%error, "no thread for the devices deadline");
        }
        if !self.lists.starting && self.lists.watch.is_none() {
            // The watch tells the lists once at its start and at each change after; it may take
            // a while to start, and the line loop does not wait for it.
            self.lists.starting = true;
            let main = self.main.clone();
            let spawned = std::thread::Builder::new().name("pylon-media-host devices".into()).spawn(move || {
                let lists = main.clone();
                let watch = pylon_voice_audio::watch_devices(move |list| {
                    let _ = lists.send(Input::Voice(VoiceInput::DeviceLists(list)));
                });
                let _ = main.send(Input::Voice(VoiceInput::Watch(watch)));
            });
            if let Err(error) = spawned {
                self.lists.starting = false;
                return std::mem::take(&mut self.lists.pending).into_iter().map(|_| Step::Refuse { message: format!("devices: no thread to read the lists: {error}"), sink: None }).collect();
            }
        }
        Vec::new()
    }

    fn set_mic(&mut self, body: Value) -> Vec<Step> {
        let change = match vp::set_mic(body) {
            Ok(change) => change,
            Err(error) => return refuse(format!("set_mic: {error}")),
        };
        let Some(sound) = self.sound.as_mut() else {
            return refuse("set_mic before voice_opened");
        };
        let mut settings = sound.settings;
        if let Some(on) = change.echo_cancellation {
            settings.echo_cancellation = on;
        }
        if let Some(choice) = change.noise_suppression {
            settings.set_noise_suppression(noise_suppression(choice));
        }
        if let Some(on) = change.gain_control {
            settings.gain_control = on;
        }
        if let Some(on) = change.gate {
            settings.gate = on;
        }
        if let Some(threshold) = change.gate_threshold {
            settings.gate_threshold = threshold;
        }
        if settings != sound.settings {
            sound.settings = settings;
            sound.audio.set_settings(settings);
        }
        if let Some(echo) = change.echo_reference.map(reference)
            && echo != sound.reference
        {
            sound.reference = echo;
            sound.audio.set_echo_reference(echo);
        }
        Vec::new()
    }

    fn set_devices(&mut self, body: Value) -> Vec<Step> {
        let devices = match vp::set_devices(body) {
            Ok(devices) => devices,
            Err(error) => return refuse(format!("set_devices: {error}")),
        };
        let Some(sound) = self.sound.as_mut() else {
            return refuse("set_devices before voice_opened");
        };
        if let Some(input) = devices.input {
            sound.announced[0] = None;
            sound.audio.set_input_device(device(&input));
            sound.input = input;
        }
        if let Some(output) = devices.output {
            sound.announced[1] = None;
            sound.audio.set_output_device(device(&output));
            sound.output = output;
        }
        Vec::new()
    }

    fn set_monitor(&mut self, body: Value) -> Vec<Step> {
        let on = match vp::set_monitor(body) {
            Ok(on) => on,
            Err(error) => return refuse(format!("set_monitor: {error}")),
        };
        let Some(sound) = self.sound.as_mut() else {
            return refuse("set_monitor before voice_opened");
        };
        sound.monitor = on;
        sound.audio.set_monitor(on);
        Vec::new()
    }

    // ─── The call ────────────────────────────────────────────────

    fn set_muted(&mut self, body: Value) -> Vec<Step> {
        let muted = match vp::set_muted(body) {
            Ok(muted) => muted,
            Err(error) => return refuse(format!("set_muted: {error}")),
        };
        if let (Some(call), Some(sound)) = (self.call.as_mut(), self.sound.as_ref()) {
            call.muted = muted;
            sound.audio.set_muted(muted);
        }
        Vec::new()
    }

    fn set_profile(&mut self, body: Value) -> Vec<Step> {
        let Some(call) = self.call.as_mut() else {
            return refuse("set_profile before voice_opened");
        };
        if call.waiting.is_some() {
            return refuse("set_profile: a profile change is waiting for start");
        }
        let change = match vp::set_profile(body) {
            Ok(change) => change,
            Err(error) => return refuse(format!("set_profile: {error}")),
        };
        if change.e2ee.is_some() != call.encrypted {
            return refuse(if call.encrypted { "set_profile: e2ee null only when open_voice's was null" } else { "set_profile: e2ee must be null as open_voice's was" });
        }
        let (session, opened, events) = match MicSession::open(MicParams {
            router_rtp_capabilities: call.router_rtp_capabilities.clone(),
            transport: change.transport,
            e2ee: change.e2ee.map(|e2ee| e2ee.0),
            opus: mic_opus(change.opus),
        }) {
            Ok(opened) => opened,
            Err(error) => return refuse(format!("set_profile: {error}")),
        };
        let generation = self.next_generation;
        self.next_generation += 1;
        forward_mic(events, self.main.clone(), generation);
        call.waiting = Some(MicSlot::new(session, generation, change.opus));
        tracing::info!(opus = change.opus.name(), "a profile change waits for start");
        say(Message::ProfileSet { opus: change.opus.name(), dtls_parameters: opened.dtls_parameters, rtp_parameters: opened.rtp_parameters })
    }

    fn add_sink(&mut self, body: Value) -> Vec<Step> {
        let named = named_sink(&body);
        let add = match vp::add_sink(body) {
            Ok(add) => add,
            Err(error) => return refuse_sink(format!("add_sink: {error}"), named),
        };
        let (Some(call), Some(sound)) = (self.call.as_mut(), self.sound.as_ref()) else {
            return refuse_sink("add_sink before voice_opened", Some(add.sink));
        };
        if call.has(add.sink) {
            return refuse_sink(format!("add_sink: sink {} is added already", add.sink), Some(add.sink));
        }
        let claim = Claim::of(add.sink, &add.rtp_parameters);
        if let Some(other) = call.claims.iter().find(|other| claim.clashes(other)) {
            return refuse_sink(claim.refusal("add_sink", other), Some(add.sink));
        }
        // A microphone's frames are bound as the microphone, a stream's sound as the stream's
        // audio with its key.
        let source = match add.kind {
            AudioKind::Microphone => SourceBinding { tag: 1, stream_key: None },
            AudioKind::StreamAudio => SourceBinding { tag: 4, stream_key: add.stream_key.clone() },
        };
        let e2ee = call.encrypted.then_some(SinkE2ee { sender: add.client, source });
        let id = match call.recv.add_audio_sink(AudioSinkParams { rtp_parameters: add.rtp_parameters, e2ee }) {
            Ok(id) => id,
            Err(error) => return refuse_sink(format!("add_sink: {}", refusal(&error)), Some(add.sink)),
        };
        sound.playout.send(PlayoutInput::Add { sink: id.0, sender: add.client, kind: add.kind, gain: add.gain, muted: add.muted });
        call.sinks.push(SinkEntry { sink: add.sink, id, client: add.client, kind: add.kind, stream_key: add.stream_key });
        call.claims.push(claim);
        call.refollow();
        tracing::info!(sink = add.sink, client = add.client, kind = add.kind.name(), "sink added");
        Vec::new()
    }

    fn add_video_sink(&mut self, body: Value) -> Vec<Step> {
        let named = named_sink(&body);
        let add = match vp::add_video_sink(body) {
            Ok(add) => add,
            Err(error) => return refuse_sink(format!("add_video_sink: {error}"), named),
        };
        let sink = add.sink;
        let Some(call) = self.call.as_mut() else {
            return refuse_sink("add_video_sink before voice_opened", Some(sink));
        };
        if call.video.is_none() {
            return refuse_sink("add_video_sink: this call receives no video", Some(sink));
        }
        if call.has(sink) {
            return refuse_sink(format!("add_video_sink: sink {sink} is added already"), Some(sink));
        }
        let claim = Claim::of(sink, &add.rtp_parameters);
        if let Some(other) = call.claims.iter().find(|other| claim.clashes(other)) {
            return refuse_sink(claim.refusal("add_video_sink", other), Some(sink));
        }
        let audio: Vec<AudioView<'_>> =
            call.sinks.iter().map(|entry| AudioView { id: entry.id, client: entry.client, kind: entry.kind, stream_key: entry.stream_key.as_deref() }).collect();
        let Some(video) = call.video.as_mut() else {
            return refuse_sink("add_video_sink: this call receives no video", Some(sink));
        };
        match video.add(&mut call.recv, add, call.encrypted, &audio) {
            Ok(()) => {
                call.claims.push(claim);
                Vec::new()
            }
            Err(message) => refuse_sink(format!("add_video_sink: {message}"), Some(sink)),
        }
    }

    fn remove_sink(&mut self, body: Value) -> Vec<Step> {
        let named = named_sink(&body);
        let sink = match vp::remove_sink(body) {
            Ok(sink) => sink,
            Err(error) => return refuse(format!("remove_sink: {error}")),
        };
        let (Some(call), Some(sound)) = (self.call.as_mut(), self.sound.as_ref()) else {
            return refuse("remove_sink before voice_opened");
        };
        let not_added = || refuse_sink(format!("remove_sink: sink {sink} is not added"), named);
        let Ok(number) = u32::try_from(sink) else {
            return not_added();
        };
        if let Some(at) = call.sinks.iter().position(|entry| entry.sink == number) {
            let entry = call.sinks.remove(at);
            if let Err(error) = call.recv.remove_sink(entry.id) {
                tracing::warn!(sink = entry.sink, %error, "remove_sink");
            }
            sound.playout.send(PlayoutInput::Remove(entry.id.0));
            call.refollow();
            tracing::info!(sink = entry.sink, "sink removed");
        } else if !call.video.as_mut().is_some_and(|video| video.remove(&mut call.recv, number)) {
            return not_added();
        }
        call.claims.retain(|claim| claim.sink != number);
        Vec::new()
    }

    fn set_sink_audio(&mut self, body: Value) -> Vec<Step> {
        let named = named_sink(&body);
        let change = match vp::set_sink_audio(body) {
            Ok(change) => change,
            Err(error) => return refuse_sink(format!("set_sink_audio: {error}"), named),
        };
        let (Some(call), Some(sound)) = (self.call.as_ref(), self.sound.as_ref()) else {
            return refuse_sink("set_sink_audio before voice_opened", named);
        };
        let sink = change.sink;
        let entry = u32::try_from(sink).ok().and_then(|number| call.sinks.iter().find(|entry| entry.sink == number));
        match entry {
            Some(entry) if entry.kind == AudioKind::StreamAudio => {
                sound.playout.send(PlayoutInput::SinkAudio { sink: entry.id.0, gain: change.gain, muted: change.muted });
                Vec::new()
            }
            Some(_) => refuse_sink(format!("set_sink_audio: sink {sink} is a microphone"), named),
            None if named.is_some_and(|number| call.has(number)) => refuse_sink(format!("set_sink_audio: sink {sink} is a video sink"), named),
            None => refuse_sink(format!("set_sink_audio: sink {sink} is not added"), named),
        }
    }

    fn set_stream_bus(&mut self, body: Value) -> Vec<Step> {
        let bus = match vp::set_stream_bus(body) {
            Ok(bus) => bus,
            Err(error) => return refuse(format!("set_stream_bus: {error}")),
        };
        if let Some(sound) = &self.sound {
            sound.playout.send(PlayoutInput::Bus { gain: bus.gain, ramp: Duration::from_secs_f64(bus.ramp_ms / 1000.0) });
        }
        Vec::new()
    }

    /// Under the test hooks: makes a video sink's hardware decoder, or the sink, fail.
    fn test_fail_video(&mut self, body: Value) -> Vec<Step> {
        let named = named_sink(&body);
        let fail = match vp::test_fail_video(body) {
            Ok(fail) => fail,
            Err(error) => return refuse_sink(format!("test_fail_video: {error}"), named),
        };
        let Some(call) = self.call.as_ref() else {
            return refuse_sink("test_fail_video before voice_opened", named);
        };
        let tried = match &call.video {
            Some(video) => video.test_fail(fail.sink, fail.part),
            None => Err(format!("sink {} is not a video sink", fail.sink)),
        };
        match tried {
            Ok(()) => Vec::new(),
            Err(message) => refuse_sink(format!("test_fail_video: {message}"), named),
        }
    }

    fn set_stream(&mut self, body: Value) -> Vec<Step> {
        let stream = match vp::set_stream(body) {
            Ok(stream) => stream,
            Err(error) => return refuse(format!("set_stream: {error}")),
        };
        if let Some(sound) = &self.sound {
            sound.playout.send(PlayoutInput::Sender { sender: stream.client, gain: stream.gain, muted: stream.muted });
        }
        Vec::new()
    }

    fn set_output(&mut self, body: Value) -> Vec<Step> {
        let output = match vp::set_output(body) {
            Ok(output) => output,
            Err(error) => return refuse(format!("set_output: {error}")),
        };
        if let (Some(call), Some(sound)) = (self.call.as_mut(), self.sound.as_ref()) {
            call.volume = output.volume.unwrap_or(call.volume);
            call.deafened = output.deafened.unwrap_or(call.deafened);
            sound.playout.send(PlayoutInput::Output { volume: call.volume, deafened: call.deafened });
        }
        Vec::new()
    }

    fn recv_key(&mut self, body: Value) -> Vec<Step> {
        let Some(call) = self.call.as_mut() else {
            return refuse("recv_key before voice_opened");
        };
        if !call.encrypted {
            return refuse("recv_key: the call was opened without e2ee");
        }
        let key = match vp::recv_key(body) {
            Ok(key) => key,
            Err(error) => return refuse(format!("recv_key: {error}")),
        };
        match call.recv.set_key(key.sender, key.format, key.epoch, key.key) {
            Ok(()) => {
                call.keys.insert((key.sender, key.epoch));
                Vec::new()
            }
            Err(error) => refuse(format!("recv_key: {error}")),
        }
    }

    fn recv_key_remove(&mut self, body: Value) -> Vec<Step> {
        let remove = match vp::recv_key_remove(body) {
            Ok(remove) => remove,
            Err(error) => return refuse(format!("recv_key_remove: {error}")),
        };
        let Some(call) = self.call.as_mut() else {
            return refuse("recv_key_remove before voice_opened");
        };
        let gone: Vec<(u64, u8)> = match (remove.sender, remove.epoch) {
            (Some(sender), Some(epoch)) => vec![(sender, epoch)],
            (sender, epoch) => call.keys.iter().filter(|(s, e)| sender.is_none_or(|x| x == *s) && epoch.is_none_or(|x| x == *e)).copied().collect(),
        };
        for (sender, epoch) in gone {
            call.keys.remove(&(sender, epoch));
            // In a call in the clear there is no key to remove.
            if call.encrypted
                && let Err(error) = call.recv.remove_key(sender, epoch)
            {
                tracing::warn!(%error, "recv_key_remove");
            }
        }
        Vec::new()
    }

    fn restart_ice(&mut self, body: Value) -> Vec<Step> {
        let restart = match vp::restart_ice(body) {
            Ok(restart) => restart,
            Err(error) => return refuse(format!("restart_ice: {error}")),
        };
        let Some(call) = self.call.as_ref() else {
            return refuse("restart_ice before voice_opened");
        };
        let result = match restart.transport {
            // After `set_profile`, the new session's transport.
            Transport::Send => call.waiting.as_ref().unwrap_or(&call.mic).session.restart_ice(&restart.ice_parameters, ICE_RESTART_LIMIT),
            Transport::Receive => call.recv.restart_ice(&restart.ice_parameters, ICE_RESTART_LIMIT),
        };
        match result {
            Ok(()) => Vec::new(),
            Err(error) => refuse(format!("restart_ice: {error}")),
        }
    }

    // ─── What the threads tell ───────────────────────────────────

    pub fn input(&mut self, input: VoiceInput) -> Vec<Step> {
        if self.closing {
            return Vec::new();
        }
        match input {
            VoiceInput::Audio(event) => self.audio_event(event),
            VoiceInput::AudioEnded if self.sound.is_some() => vec![Step::Fatal("the audio's thread ended without closing".into())],
            VoiceInput::PlayoutEnded if self.sound.is_some() => vec![Step::Fatal("the playout's thread ended without closing".into())],
            VoiceInput::AudioEnded | VoiceInput::PlayoutEnded => Vec::new(),
            VoiceInput::Mic(generation, event) => self.mic_event(generation, event),
            VoiceInput::Recv(event) => self.recv_event(event),
            VoiceInput::Talking { sender, talking } => say(Message::RemoteTalking { client: sender.to_string(), talking }),
            VoiceInput::Tick(ticks) if ticks == self.ticks => self.stats(),
            VoiceInput::Tick(_) => Vec::new(),
            VoiceInput::DeviceLists(lists) => self.device_lists(lists),
            VoiceInput::Watch(result) => self.watch_started(result),
            VoiceInput::DevicesDue(asked) => self.devices_due(asked),
            VoiceInput::Video(input) => {
                let told = self.call.as_mut().and_then(|call| {
                    let received = call.recv_stats.as_ref();
                    call.video.as_mut().and_then(|video| video.input(&mut call.recv, received, input))
                });
                told.map(say).unwrap_or_default()
            }
        }
    }

    fn audio_event(&mut self, event: AudioEvent) -> Vec<Step> {
        let Some(sound) = self.sound.as_mut() else {
            return Vec::new();
        };
        match event {
            AudioEvent::MicLevel(level) => say(Message::MicLevel {
                level: level.level.clamp(0.0, 100.0),
                gate_open: level.gate_open,
                gate_gain: level.gate_gain,
                threshold: level.threshold,
                input_dbfs: dbfs(level.input_dbfs),
                output_dbfs: dbfs(level.output_dbfs),
            }),
            AudioEvent::MicSpeaking { sound, talking } => say(Message::MicSpeaking { sound, talking }),
            AudioEvent::Chain(report) => {
                sound.overruns = report.capture_dropped;
                let cancelling = sound.settings.echo_cancellation && sound.settings.profile == Profile::Speech;
                sound.erle_db = report.erle_db.filter(|_| cancelling);
                sound.drift_ppm = report.drift_ppm;
                Vec::new()
            }
            AudioEvent::Figures(figures) => {
                if figures.way == Way::Input {
                    sound.reopens = figures.reopens;
                }
                Vec::new()
            }
            AudioEvent::Device { way, state, id, name, again } => {
                let side = match way {
                    Way::Input => 0,
                    Way::Output => 1,
                    _ => return Vec::new(),
                };
                let announced = sound.announced[side].take();
                if state == DeviceState::Open && announced.is_some() && announced == id {
                    // The open the answer named already.
                    return Vec::new();
                }
                // The output told again, not reopened, keeps counting from its open.
                if way == Way::Output && state == DeviceState::Open && !again {
                    sound.underruns_at_open = lock(&sound.playout.figures).underruns;
                }
                let state = match state {
                    DeviceState::Open => "open",
                    DeviceState::Lost => "lost",
                };
                tracing::info!(way = way.as_str(), state, id = id.as_deref(), "device");
                say(if way == Way::Input { Message::MicDevice { state, id, name } } else { Message::SpeakerDevice { state, id, name } })
            }
            AudioEvent::Stream { way, event, .. } => {
                tracing::debug!(way = way.as_str(), ?event, "device stream");
                Vec::new()
            }
            AudioEvent::Reopen(note) => {
                tracing::debug!(?note, "device reopen");
                Vec::new()
            }
            AudioEvent::EchoReference(note) => {
                tracing::info!(?note, "echo reference");
                Vec::new()
            }
            AudioEvent::DeviceList(_) => Vec::new(),
        }
    }

    fn mic_event(&mut self, generation: u64, event: MicEvent) -> Vec<Step> {
        let Some(call) = self.call.as_mut() else {
            return Vec::new();
        };
        let current = call.mic.generation == generation;
        let waiting = call.waiting.as_ref().is_some_and(|slot| slot.generation == generation);
        if !current && !waiting {
            // A session the profile change closed.
            return Vec::new();
        }
        // After `set_profile`, the send transport is the new session's.
        let send = if call.waiting.is_some() { waiting } else { current };
        let slot = if current { &mut call.mic } else if let Some(slot) = call.waiting.as_mut() { slot } else { return Vec::new() };
        match event {
            MicEvent::IceState(state) if send => say(Message::IceState { state, transport: "send" }),
            MicEvent::Connected if send => {
                call.send_connected = true;
                say(Message::Connected { transport: "send" })
            }
            MicEvent::IceRestart(outcome) if send => say(ice_restart("send", outcome)),
            MicEvent::Stats(stats) => {
                slot.stats = Some(stats);
                Vec::new()
            }
            MicEvent::Error { message, fatal } => say(Message::Error { message: format!("microphone: {message}"), fatal, sink: None }),
            MicEvent::Closed(reason) => closed(reason),
            MicEvent::RouteLost(lost) => {
                tracing::warn!(error = %lost.error, address_gone = lost.address_gone, "microphone: no route to the node");
                Vec::new()
            }
            MicEvent::Voice(_) | MicEvent::IceState(_) | MicEvent::Connected | MicEvent::IceRestart(_) => Vec::new(),
        }
    }

    fn recv_event(&mut self, event: RecvEvent) -> Vec<Step> {
        let Some(call) = self.call.as_mut() else {
            return Vec::new();
        };
        match event {
            RecvEvent::IceState(state) => say(Message::IceState { state, transport: "receive" }),
            RecvEvent::Connected => {
                call.recv_connected = true;
                say(Message::Connected { transport: "receive" })
            }
            RecvEvent::IceRestart(outcome) => say(ice_restart("receive", outcome)),
            RecvEvent::Stats(stats) => {
                if let Some(video) = call.video.as_mut() {
                    video.received(&stats);
                }
                call.recv_stats = Some(stats);
                Vec::new()
            }
            RecvEvent::VideoSinkFailed { sink, reason, message } => {
                let received = call.recv_stats.as_ref();
                let told = call.video.as_mut().and_then(|video| video.receive_failed(&mut call.recv, received, sink, reason, message));
                told.map(say).unwrap_or_default()
            }
            RecvEvent::Error { message, fatal } => say(Message::Error { message: format!("receive: {message}"), fatal, sink: None }),
            RecvEvent::Closed(reason) => closed(reason),
            RecvEvent::RouteLost(lost) => {
                tracing::warn!(error = %lost.error, address_gone = lost.address_gone, "receive: no route to the node");
                Vec::new()
            }
        }
    }

    fn device_lists(&mut self, lists: DeviceLists) -> Vec<Step> {
        let (inputs, outputs) = device_out(&lists);
        let mut steps = Vec::new();
        if !self.lists.pending.is_empty() {
            for _ in std::mem::take(&mut self.lists.pending) {
                steps.push(Step::Say(Box::new(Message::Devices { inputs: inputs.clone(), outputs: outputs.clone() })));
            }
        } else if self.lists.last.as_ref() != Some(&lists) {
            steps.push(Step::Say(Box::new(Message::DevicesChanged { inputs, outputs })));
        }
        self.lists.last = Some(lists);
        steps
    }

    fn watch_started(&mut self, result: Result<DeviceWatch, String>) -> Vec<Step> {
        self.lists.starting = false;
        match result {
            Ok(watch) => {
                self.lists.watch = Some(watch);
                Vec::new()
            }
            Err(error) => {
                tracing::warn!(%error, "the device lists cannot be read");
                std::mem::take(&mut self.lists.pending).into_iter().map(|_| Step::Refuse { message: format!("devices: {error}"), sink: None }).collect()
            }
        }
    }

    /// The `devices` requests read at `asked` or before are refused if still not answered.
    fn devices_due(&mut self, asked: Instant) -> Vec<Step> {
        let mut steps = Vec::new();
        while self.lists.pending.front().is_some_and(|at| *at <= asked) {
            self.lists.pending.pop_front();
            steps.push(Step::Refuse { message: "devices: the OS's device lists did not come in time".into(), sink: None });
        }
        if !steps.is_empty() {
            tracing::warn!(refused = steps.len(), "the device lists did not come in time");
        }
        steps
    }

    fn stats(&mut self) -> Vec<Step> {
        if self.sound.is_none() {
            return Vec::new();
        }
        // The video rows first: they ask the decoders and the presenter, which take no lock of
        // the playout's.
        let mut steps = Vec::new();
        let video_rows = self.call.as_mut().filter(|call| call.recv_connected).map(|call| {
            let received = call.recv_stats.as_ref();
            if let Some(video) = call.video.as_mut() {
                for message in video.check_presenter(&mut call.recv, received) {
                    steps.push(Step::Say(Box::new(message)));
                }
                video.rows(received)
            } else {
                Vec::new()
            }
        });
        let Some(sound) = self.sound.as_ref() else {
            return Vec::new();
        };
        let figures = lock(&sound.playout.figures);
        let now = Instant::now();
        let call = self.call.as_ref();
        let mic = call.filter(|call| call.send_connected).map(|call| MicOut {
            opus: call.mic.opus.name(),
            muted: call.muted || sound.monitor,
            session: call.mic.stats(),
        });
        let receive = call.filter(|call| call.recv_connected).map(|call| {
            let stats = call.recv_stats.as_ref();
            let sinks = call
                .sinks
                .iter()
                .map(|entry| {
                    let mut out = SinkOut::new(entry.sink, entry.client, entry.kind, entry.stream_key.clone());
                    if let Some(got) = stats.and_then(|stats| stats.sinks.iter().find(|s| s.sink == entry.id)) {
                        out.packets = got.packets;
                        out.bytes = got.bytes;
                        out.loss_fraction = got.loss_fraction;
                        out.nacks = got.nacks;
                        out.decrypt_drops = got.decrypt_drops;
                    }
                    if let Some(played) = figures.streams.get(&entry.id.0) {
                        out.lost = played.lost;
                        out.fec_recovered = played.fec_recovered;
                        out.concealed_ms = played.concealed_ms;
                        out.delay_ms = played.current_delay_ms;
                        out.target_delay_ms = played.target_delay_ms;
                        out.jitter_ms = played.jitter_ms;
                        out.underruns = played.underruns;
                        // A stream's sound held to its picture, once it has capture times.
                        let grouped = entry.kind == AudioKind::StreamAudio && call.video.as_ref().is_some_and(|video| video.holds(entry.id));
                        if grouped && call.reports.get(entry.id).is_some() {
                            out.sync_hold_ms = Some(played.hold_ms);
                        }
                    }
                    out
                })
                .collect();
            ReceiveOut {
                ms_since_open: stats.map_or_else(|| call.recv_opened_at.elapsed().as_millis() as u64, |stats| stats.ms_since_open),
                dtls_version: stats.and_then(|stats| stats.dtls_version.clone()),
                sinks,
                video_sinks: video_rows.clone().unwrap_or_default(),
            }
        });
        // An output on the default with no device of the OS's has a stream and no device.
        let speaker = sound.audio.output_device().is_some().then(|| SpeakerOut {
            lead_ms: figures.lead.filter(|(_, at)| now.saturating_duration_since(*at) < LEAD_FRESH).map(|(lead, _)| lead),
            underruns: figures.underruns.saturating_sub(sound.underruns_at_open),
        });
        let stats = VoiceStats {
            ms_since_open: sound.opened_at.elapsed().as_millis() as u64,
            capture: CaptureStats { overruns: sound.overruns, reopens: sound.reopens },
            chain: ChainStats { erle_db: sound.erle_db, drift_ppm: sound.drift_ppm },
            mic,
            receive,
            speaker,
        };
        drop(figures);
        steps.push(Step::Say(Box::new(Message::Stats(stats))));
        steps
    }

    /// Stops everything: the sessions first, so nothing more is sent, then the audio.
    pub fn close(&mut self) {
        self.closing = true;
        if let Some(mut call) = self.call.take() {
            if let Some(mut waiting) = call.waiting.take() {
                waiting.session.close();
            }
            call.mic.session.close();
            if let Some(mut video) = call.video.take() {
                video.close(&mut call.recv);
            }
            call.recv.close();
        }
        if let Some(mut sound) = self.sound.take() {
            sound.ticker.stop();
            sound.playout.stop();
            sound.audio.stop();
        }
        if let Some(mut watch) = self.lists.watch.take() {
            watch.stop();
        }
    }
}

/// Waits a moment for the devices opening, so that the answer names them; what is still opening
/// after `OPEN_WAIT` is told when it opens. Meanwhile the line loop reads nothing.
fn wait_for_opens(audio: &VoiceAudio) {
    let until = Instant::now() + OPEN_WAIT;
    while audio.opening() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn ice_restart(transport: &'static str, outcome: IceRestartOutcome) -> Message {
    let (outcome, reason) = match outcome {
        IceRestartOutcome::Connected => ("connected", None),
        IceRestartOutcome::Failed { reason } => ("failed", Some(reason)),
        IceRestartOutcome::Superseded => ("superseded", None),
    };
    Message::IceRestart { transport, outcome, reason }
}

/// A session of the call stopped by itself: the transport went, or a fatal error came first.
fn closed(reason: CloseReason) -> Vec<Step> {
    match reason {
        // Only the sidecar closes a session, and not one it still listens to.
        CloseReason::Requested => Vec::new(),
        CloseReason::Disconnected => vec![Step::Finish("disconnected", 1)],
        CloseReason::Error => vec![Step::Finish("error", 1)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A voice on the OS's devices that never starts a device watch here: each test says the
    /// watch is starting already. What it tells the main loop goes nowhere.
    fn voice() -> Voice {
        let (main, _) = mpsc::channel();
        let mut voice = Voice::new(Flags::default(), main);
        voice.lists.starting = true;
        voice
    }

    fn answered(steps: &[Step]) -> bool {
        matches!(steps, [Step::Say(message)] if matches!(**message, Message::Devices { .. }))
    }

    #[test]
    fn a_devices_request_after_the_watchs_first_lists_and_before_its_start_is_answered_with_them() {
        let mut voice = voice();
        let first = voice.devices();
        assert!(first.is_empty());
        // The watch tells its first lists before it has started: the request waiting is answered.
        assert!(answered(&voice.input(VoiceInput::DeviceLists(pylon_voice_audio::test_device_lists()))));
        // One more before the watch is told started.
        let steps = voice.devices();
        assert!(answered(&steps), "{steps:?}");
        assert!(voice.lists.pending.is_empty());
    }

    #[test]
    fn a_devices_request_whose_lists_have_not_come_when_it_is_due_is_refused() {
        let mut voice = voice();
        assert!(voice.devices().is_empty());
        std::thread::sleep(Duration::from_millis(20));
        assert!(voice.devices().is_empty());
        let (first, second) = (voice.lists.pending[0], voice.lists.pending[1]);
        let steps = voice.input(VoiceInput::DevicesDue(first));
        assert!(matches!(&steps[..], [Step::Refuse { message, sink: None }] if message.starts_with("devices: ")), "{steps:?}");
        // The second waits for its own time; the lists come first, and answer it.
        assert_eq!(voice.lists.pending, [second]);
        assert!(answered(&voice.input(VoiceInput::DeviceLists(pylon_voice_audio::test_device_lists()))));
        assert!(voice.input(VoiceInput::DevicesDue(second)).is_empty());
    }
}
