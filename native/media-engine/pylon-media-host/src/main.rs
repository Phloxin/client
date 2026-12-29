// The sidecar: a host program starts it and drives one `pylon_media::Engine` with JSON lines on
// stdin and stdout (PROTOCOL.md), or, in a build with the `voice` feature, the voice of a call
// (`voice`). Logs go to stderr, stdout carries nothing but the protocol.
//
//   pylon-media-host [--insecure-plain] [--test-hooks]
//
// PYLON_MEDIA_LOG sets the log filter (default `info`).

#[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
mod frames;
mod protocol;
#[cfg(all(feature = "video", target_os = "linux"))]
mod test_source;
#[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
mod video;
#[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
mod voice;
#[cfg(test)]
mod voice_host_tests;
mod voice_protocol;

use std::{
    io::{BufRead, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use pylon_media::{
    CloseReason, Engine, Event, FileSource, OpenParams, PreviewFrame, PreviewTap, Source, SyntheticSource, VideoCodec,
    audio::AudioSource,
    video::{Preview, PreviewEvent},
};
use serde_json::Value;

use protocol::{AudioMode, ParseError, PreviewMode, Reply, Request, SourceSpec};

#[cfg(all(feature = "capture", any(target_os = "linux", target_os = "windows")))]
use pylon_media::video::capture::{CaptureEvent, ScreenCapture};

/// A running screen capture, or nothing in a build without the feature.
#[cfg(not(all(feature = "capture", any(target_os = "linux", target_os = "windows"))))]
struct ScreenCapture;

#[cfg(not(all(feature = "capture", any(target_os = "linux", target_os = "windows"))))]
impl ScreenCapture {
    fn stop(&self) {}
}

/// Once the process has decided to exit, it is gone this long after whatever its threads do.
const EXIT_WATCHDOG: Duration = Duration::from_secs(2);
/// Stream preview frames handed to the main loop and not yet written, at most: one more is dropped
/// for the preview, never waited for.
const PREVIEW_FRAMES_IN_FLIGHT: usize = 8;

#[derive(Clone, Copy, Debug, Default)]
struct Flags {
    insecure_plain: bool,
    test_hooks: bool,
}

/// What the main loop waits on.
enum Input {
    Line(String),
    EndOfInput,
    Engine(Event),
    #[cfg_attr(not(all(feature = "capture", any(target_os = "linux", target_os = "windows"))), allow(dead_code))]
    Capture(CaptureNews),
    Preview(PreviewNews),
    /// A frame of the stream preview, with the generation of the tap it came through.
    /// Plaintext video: never logged.
    PreviewFrame(u64, PreviewFrame),
    /// What the voice's sessions and audio tell.
    #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
    Voice(voice::VoiceInput),
}

/// What the sharer's preview reports. No `Debug`: it holds the picture.
enum PreviewNews {
    /// The JPEG as base64.
    Picture { width: u32, height: u32, jpeg: String },
    /// The preview stopped.
    Failed(String),
}

/// What the screen capture reports.
#[derive(Debug)]
#[cfg_attr(not(all(feature = "capture", any(target_os = "linux", target_os = "windows"))), allow(dead_code))]
enum CaptureNews {
    Ready(Reply),
    /// Never on Windows, where nobody is asked.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    Cancelled,
    Failed(String),
    Changed { width: u32, height: u32 },
    Ended,
}

enum Next {
    Continue,
    Exit(i32),
}

/// What the session's source can change its codec to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceKind {
    /// The file and synthetic sources (named) send their H264 as it is, in either profile; never
    /// AV1, nor from AV1 (the file is IVF then).
    Bitstream(&'static str),
    /// The pattern and the screen, through the hardware encoder: the codecs `hello` lists.
    Encoder,
}

impl SourceKind {
    /// Why a change from `from` to `to` cannot be made, `None` when it can; `codecs` what `hello`
    /// said this sidecar encodes.
    fn refuses(self, from: VideoCodec, to: VideoCodec, codecs: &[&str]) -> Option<String> {
        match self {
            SourceKind::Bitstream(name) if (from == VideoCodec::Av1) != (to == VideoCodec::Av1) => {
                Some(format!("the {name} source sends its {} as it is, it cannot change to {}", from.name(), to.name()))
            }
            SourceKind::Bitstream(_) => None,
            SourceKind::Encoder if !codecs.contains(&to.name()) => Some(format!("this sidecar cannot encode {} here", to.name())),
            SourceKind::Encoder => None,
        }
    }
}

/// What `hello` says of the GPU: the codecs encoded (`codecs`), and what is decoded and whether
/// pictures can be handed out (`video`, in a sidecar that hands them out here).
#[derive(Clone, Debug, PartialEq)]
struct GpuAnswers {
    codecs: Vec<&'static str>,
    video: Option<voice_protocol::VideoHello>,
}

/// How `hello` asks the GPU: the encoder's checks (`codecs`), then, in a sidecar that hands
/// pictures out here, the decode probe (`video`), in that order on one thread.
#[derive(Clone, Copy)]
struct GpuQuestions {
    codecs: fn() -> Vec<&'static str>,
    video: Option<fn() -> voice_protocol::VideoHello>,
}

impl GpuQuestions {
    /// The GPU's questions asked: the encoder's checks and the decode probe.
    fn asked() -> GpuQuestions {
        GpuQuestions::of(hello_codecs, video_hello)
    }

    /// The encoder's checks `codecs`, then the decode probe `video` where pictures are handed out.
    fn of(codecs: fn() -> Vec<&'static str>, video: fn() -> voice_protocol::VideoHello) -> GpuQuestions {
        GpuQuestions { codecs, video: VIDEO_OUT.then_some(video) }
    }

    /// For tests that must not touch the GPU: nothing asked, H264 alone encoded, every codec said to
    /// be decoded in software and surfaces to be made. A video sink that gets past every check
    /// opens the GPU all the same.
    fn without_the_gpu() -> GpuQuestions {
        GpuQuestions::of(|| vec![VideoCodec::H264.name()], decoded_in_software)
    }
}

/// Every codec decoded in software, and surfaces made: what a sidecar asked without the GPU says.
fn decoded_in_software() -> voice_protocol::VideoHello {
    let software = |codec: &'static str| voice_protocol::CodecDecode { codec, hardware: false, software: true };
    voice_protocol::VideoHello { decode: ["H264", "H264High", "VP9", "AV1"].map(software).to_vec(), surfaces: true }
}

/// One answer of `hello`'s GPU questions, handed back as it comes.
enum GpuAnswer {
    Codecs(Vec<&'static str>),
    Video(voice_protocol::VideoHello),
}

/// How long `hello` waits for the GPU's answers: a driver that hangs while it is opened must not
/// hold `hello`, and with it native voice (the app waits 10 s for it).
const HELLO_DEADLINE: Duration = Duration::from_secs(2);

/// The GPU's answers for `hello`: `questions` asked in turn on a thread of their own, each answer
/// taken as it comes, all of them waited for at most `within`. One that has not come by then is
/// said as a machine without a GPU says it (`codecs` H264 alone; `video` no hardware, no surfaces),
/// the thread left behind. So a decode probe that hangs leaves the encoder's codecs, and an encoder
/// check that hangs leaves both unanswered, the probe coming after it.
fn gpu_answers(questions: GpuQuestions, within: Duration) -> GpuAnswers {
    let until = Instant::now() + within;
    let (told, answers) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("pylon-media-host gpu questions".into()).spawn(move || {
        if told.send(GpuAnswer::Codecs((questions.codecs)())).is_ok()
            && let Some(video) = questions.video
        {
            let _ = told.send(GpuAnswer::Video(video()));
        }
    });
    let (mut codecs, mut video) = (None, None);
    match spawned {
        Err(error) => tracing::error!(%error, "no thread for the GPU's questions"),
        Ok(_) => {
            while codecs.is_none() || (questions.video.is_some() && video.is_none()) {
                match answers.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(GpuAnswer::Codecs(answer)) => codecs = Some(answer),
                    Ok(GpuAnswer::Video(answer)) => video = Some(answer),
                    Err(_) => {
                        tracing::error!(
                            ms = within.as_millis() as u64,
                            encoder = codecs.is_some(),
                            probe = video.is_some(),
                            "the GPU's questions did not all come back in time: what did not is said as without a GPU"
                        );
                        break;
                    }
                }
            }
        }
    }
    GpuAnswers {
        codecs: codecs.unwrap_or_else(|| vec![VideoCodec::H264.name()]),
        video: questions.video.map(|_| video.unwrap_or_else(voice_protocol::VideoHello::unanswered)),
    }
}

/// Whether this sidecar receives pictures in its voice process and hands them out here.
#[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
const VIDEO_OUT: bool = VOICE && frames::PICTURES_HANDED_OUT;
#[cfg(not(all(feature = "video", any(target_os = "linux", target_os = "windows"))))]
const VIDEO_OUT: bool = false;

/// `hello.video`, from the decode probe in the layout the frame channel's pictures have.
#[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
fn video_hello() -> voice_protocol::VideoHello {
    use pylon_media::{
        RecvCodec,
        video::decode::{SurfaceLayout, probe},
    };
    let probe = probe(SurfaceLayout::Linear);
    let decode = probe
        .decode
        .iter()
        // No H265 stream is received yet.
        .filter(|support| support.codec != RecvCodec::H265)
        .map(|support| voice_protocol::CodecDecode { codec: support.codec.name(), hardware: support.hardware, software: support.software })
        .collect();
    voice_protocol::VideoHello { decode, surfaces: probe.surfaces }
}

#[cfg(not(all(feature = "video", any(target_os = "linux", target_os = "windows"))))]
fn video_hello() -> voice_protocol::VideoHello {
    voice_protocol::VideoHello::unanswered()
}

struct Host<W: FnMut(&str) -> bool> {
    flags: Flags,
    started_at: Instant,
    write: W,
    inputs: Sender<Input>,
    hello: bool,
    open_tried: bool,
    engine: Option<Engine>,
    source: Option<Box<dyn Source>>,
    /// The audio's source, when the open gave its RTP parameters, until the first `start`.
    audio_source: Option<Box<dyn AudioSource>>,
    /// The audio was started and has not ended.
    audio_running: bool,
    started: bool,
    /// The codec of the stream being sent, and what the session's source may change it to.
    codec: VideoCodec,
    source_kind: Option<SourceKind>,
    /// A stream `set_codec` made after the source started, waiting for `start`.
    stream_waiting: bool,
    capture_tried: bool,
    capture: Option<ScreenCapture>,
    capture_ready: bool,
    /// The source's preview, once opened with a source that has a picture.
    preview: Option<Arc<Preview>>,
    /// Why there is none, for a source without a picture.
    preview_refused: Option<&'static str>,
    /// Whether a JPEG preview or the stream preview was asked for last.
    jpeg_preview_on: bool,
    stream_preview_on: bool,
    /// Stream preview frames handed over and not yet written.
    preview_in_flight: Arc<AtomicUsize>,
    /// The generation of the stream preview's tap now: only its frames are written.
    stream_generation: u64,
    /// Armed on the first decision to exit, `None` in tests.
    exit_watchdog: Option<Duration>,
    exiting: bool,
    /// The voice of a call, idle until `open_voice` or `open_voice_preview`.
    #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
    voice: voice::Voice,
    /// Where pictures go: the host's window, once `frame_channel` named it.
    #[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
    frame_channel: frames::FrameChannel,
    /// The synthetic picture sources of the test hooks, made at their first request.
    #[cfg(all(feature = "video", target_os = "linux"))]
    test_sources: Option<test_source::TestSources>,
    /// What `hello` said this sidecar encodes.
    codecs: Vec<&'static str>,
    /// How `hello` asks the GPU, and how long it waits for the answers.
    gpu_questions: GpuQuestions,
    hello_deadline: Duration,
}

impl<W: FnMut(&str) -> bool> Host<W> {
    fn new(flags: Flags, write: W, inputs: Sender<Input>) -> Self {
        Host {
            #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
            voice: voice::Voice::new(flags, inputs.clone()),
            #[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
            frame_channel: frames::FrameChannel::new(),
            #[cfg(all(feature = "video", target_os = "linux"))]
            test_sources: None,
            codecs: vec![VideoCodec::H264.name()],
            // A test asks no GPU.
            gpu_questions: if cfg!(test) { GpuQuestions::without_the_gpu() } else { GpuQuestions::asked() },
            hello_deadline: HELLO_DEADLINE,
            exit_watchdog: None,
            exiting: false,
            flags,
            started_at: Instant::now(),
            write,
            inputs,
            hello: false,
            open_tried: false,
            engine: None,
            source: None,
            audio_source: None,
            audio_running: false,
            started: false,
            codec: VideoCodec::H264,
            source_kind: None,
            stream_waiting: false,
            capture_tried: false,
            capture: None,
            capture_ready: false,
            preview: None,
            preview_refused: None,
            jpeg_preview_on: false,
            stream_preview_on: false,
            preview_in_flight: Arc::new(AtomicUsize::new(0)),
            stream_generation: 0,
        }
    }

    /// Writes one message. False once the host can no longer be reached.
    fn reply(&mut self, reply: Reply) -> bool {
        let t_ms = self.started_at.elapsed().as_secs_f64() * 1000.0;
        (self.write)(&reply.to_line(t_ms))
    }

    fn error(&mut self, message: impl Into<String>) -> Next {
        let message = message.into();
        tracing::warn!(%message, "error");
        self.go_on(Reply::Error { message, fatal: false })
    }

    fn go_on(&mut self, reply: Reply) -> Next {
        if self.reply(reply) {
            Next::Continue
        } else {
            self.host_gone()
        }
    }

    fn host_gone(&mut self) -> Next {
        tracing::error!("stdout is closed, stopping");
        self.close_engine(1);
        Next::Exit(1)
    }

    /// Stops the capture and the engine on the way to exiting with `code`.
    fn close_engine(&mut self, code: i32) {
        if !self.exiting {
            self.exiting = true;
            if let Some(after) = self.exit_watchdog {
                arm_watchdog(after, code, hard_exit);
            }
        }
        // The capture stops first, so a source waiting on it ends and the engine can be joined.
        if let Some(capture) = &self.capture {
            capture.stop();
        }
        if let Some(mut engine) = self.engine.take() {
            engine.close();
        }
        // After the engine, whose source takes frames from it. Closes the portal's session.
        self.capture = None;
        #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
        self.voice.close();
        #[cfg(all(feature = "video", target_os = "linux"))]
        if let Some(sources) = &mut self.test_sources {
            sources.close();
        }
        // The window learns at once that no more pictures come.
        #[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
        self.frame_channel.close();
    }

    /// `frame_channel` and the requests of the synthetic picture sources, answered here; `None`
    /// for any other line.
    #[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
    fn video_line(&mut self, line: &str) -> Option<Next> {
        const SOURCE_REQUESTS: [&str; 3] = ["test_video_source", "test_video_source_stop", "test_video_source_stats"];
        let value: Value = serde_json::from_str(line).ok()?;
        let object = value.as_object().filter(|o| o.len() == 1)?;
        let (name, body) = object.iter().next()?;
        if name != "frame_channel" && !SOURCE_REQUESTS.contains(&name.as_str()) {
            return None;
        }
        if !self.hello {
            return Some(self.error("hello must come first"));
        }
        if name == "frame_channel" {
            if !frames::PICTURES_HANDED_OUT {
                return Some(self.error(frames::NOT_HERE));
            }
            let Some(target) = frames::target(body) else {
                return Some(self.error(frames::BODY_REFUSAL));
            };
            return Some(match self.frame_channel.connect(&target) {
                Ok(()) => {
                    tracing::info!("frame channel connected");
                    Next::Continue
                }
                Err(e) => self.error(format!("frame_channel: {e}")),
            });
        }
        if !self.flags.test_hooks {
            return Some(self.error(format!("{name} is refused without --test-hooks")));
        }
        self.test_source_request(name, body)
    }

    /// A request of the synthetic picture sources, test hooks on.
    #[cfg(all(feature = "video", target_os = "linux"))]
    fn test_source_request(&mut self, name: &str, body: &Value) -> Option<Next> {
        let (channel, started_at) = (self.frame_channel.clone(), self.started_at);
        let sources = self.test_sources.get_or_insert_with(|| test_source::TestSources::new(channel, started_at));
        Some(match sources.request(name, body) {
            Ok(Some(answer)) => {
                if (self.write)(&answer) {
                    Next::Continue
                } else {
                    self.host_gone()
                }
            }
            Ok(None) => Next::Continue,
            Err(message) => self.error(message),
        })
    }

    /// No synthetic picture source where no picture is handed out.
    #[cfg(all(feature = "video", not(target_os = "linux")))]
    fn test_source_request(&mut self, name: &str, _body: &Value) -> Option<Next> {
        Some(self.error(format!("{name}: pictures are not handed out on this system")))
    }

    /// Stops the engine, writes `closed` while it still can, and exits with `code`.
    fn finish(&mut self, reason: &'static str, code: i32) -> Next {
        self.close_engine(code);
        self.reply(Reply::Closed { reason });
        tracing::info!(reason, code, "exit");
        Next::Exit(code)
    }

    fn fatal(&mut self, message: impl Into<String>) -> Next {
        let message = message.into();
        tracing::error!(%message, "fatal");
        self.close_engine(1);
        self.reply(Reply::Error { message, fatal: true });
        self.finish("error", 1)
    }

    fn line(&mut self, line: &str) -> Next {
        if line.trim().is_empty() {
            return Next::Continue;
        }
        #[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
        if let Some(next) = self.video_line(line) {
            return next;
        }
        let request = match protocol::parse(line) {
            Ok(request) => request,
            // A share's request in a voice process is refused before its fields are read.
            Err(ParseError::Invalid { name, .. }) if self.hello && self.is_voice() && voice_protocol::SHARE_ONLY.contains(&name.as_str()) => {
                return self.error(format!("{name}: not in a voice process"));
            }
            // A malformed `open` is a failed open, which ends the process like any other.
            Err(ParseError::Invalid { name, message }) if name == "open" && self.hello && !self.open_tried => {
                self.open_tried = true;
                return self.fatal(format!("open: {message}"));
            }
            Err(error) => return self.error(error.to_string()),
        };

        if !self.hello {
            return match request {
                Request::Close {} => self.finish("close", 0),
                Request::Hello { protocol: protocol::PROTOCOL } => {
                    self.hello = true;
                    let mut sources = vec!["file"];
                    if cfg!(all(feature = "encode", any(target_os = "linux", target_os = "windows"))) {
                        sources.push("pattern");
                    }
                    if cfg!(all(feature = "capture", any(target_os = "linux", target_os = "windows"))) {
                        sources.push("screen");
                    }
                    if self.flags.test_hooks {
                        sources.push("synthetic");
                    }
                    let answers = gpu_answers(self.gpu_questions, self.hello_deadline);
                    self.codecs = answers.codecs.clone();
                    self.pictures(answers.video.clone());
                    if VOICE {
                        // The share's fields, and what this sidecar's voice takes.
                        return self.go_on(Reply::Voice(voice_protocol::Message::Hello {
                            protocol: protocol::PROTOCOL,
                            engine: env!("CARGO_PKG_VERSION"),
                            codecs: answers.codecs,
                            sources,
                            audio_backends: pylon_media::audio::CAPTURE_BACKEND.into_iter().collect(),
                            voice: voice_protocol::HELLO,
                            video: answers.video,
                        }));
                    }
                    self.go_on(Reply::Hello {
                        protocol: protocol::PROTOCOL,
                        engine: env!("CARGO_PKG_VERSION"),
                        codecs: answers.codecs,
                        sources,
                        audio_backends: pylon_media::audio::CAPTURE_BACKEND.into_iter().collect(),
                    })
                }
                Request::Hello { protocol } => self.fatal(format!("protocol {protocol} is not spoken here, only {}", protocol::PROTOCOL)),
                _ => self.error("hello must come first"),
            };
        }

        if let Some(name) = share_only(&request)
            && self.is_voice()
        {
            return self.error(format!("{name}: not in a voice process"));
        }
        match request {
            Request::Voice(request) => self.voice_request(request.name, request.body),
            #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
            Request::Start {} if self.is_voice() => {
                let steps = self.voice.start();
                self.voice_steps(steps)
            }
            #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
            Request::Key(key) if self.is_voice() => {
                let steps = self.voice.key(&key);
                self.voice_steps(steps)
            }
            Request::Hello { .. } => self.error("hello was already answered"),
            Request::Capture(protocol::Capture::Screen(screen)) => {
                if self.open_tried {
                    return self.error("capture must come before open");
                }
                if self.capture_tried {
                    return self.error("one capture per process");
                }
                self.capture_tried = true;
                match start_capture(screen, self.inputs.clone()) {
                    Ok(capture) => {
                        self.capture = Some(capture);
                        Next::Continue
                    }
                    Err(e) => self.fatal(format!("capture: {e}")),
                }
            }
            Request::Open(open) => self.open(open),
            Request::Start {} => {
                let Some(engine) = self.engine.as_mut() else {
                    return self.error("start before opened");
                };
                // The first starts the source (with a stream made before it, if any), one after
                // `codec_set` that stream.
                let result = if let Some(source) = self.source.take() {
                    engine.start(source)
                } else if std::mem::take(&mut self.stream_waiting) {
                    engine.start_stream()
                } else {
                    return self.error("already started");
                };
                match result {
                    Ok(()) => {
                        self.started = true;
                        self.start_audio()
                    }
                    Err(e) => self.error(format!("start: {e}")),
                }
            }
            Request::SetCodec { codec } => self.set_codec(codec.to_engine()),
            Request::Key(key) => self.with_engine("key", |engine| {
                let bytes = protocol::decode_key(&key.key)?;
                engine.set_key(key.format, key.epoch, bytes).map_err(|e| e.to_string())
            }),
            Request::SetMaxBitrate { bps } => self.with_engine("set_max_bitrate", |engine| engine.set_max_bitrate(bps)),
            Request::Preview(asked) => {
                if self.engine.is_none() {
                    return self.error("preview before opened");
                }
                if let Some(refused) = self.preview_refused {
                    return self.error(format!("preview: {refused}"));
                }
                let result = match asked.mode {
                    PreviewMode::Jpeg => self.jpeg_preview(&asked),
                    PreviewMode::Stream if asked.fps > 0 => self.stream_preview(true),
                    // `fps` 0 in either mode stops both.
                    PreviewMode::Stream => self.stop_jpeg_preview().and_then(|()| self.stream_preview(false)),
                };
                match result {
                    Ok(()) => Next::Continue,
                    Err(e) => self.error(format!("preview: {e}")),
                }
            }
            Request::TestDropMedia { count } => {
                if !self.flags.test_hooks {
                    return self.error("test_drop_media is refused without --test-hooks");
                }
                self.with_engine("test_drop_media", |engine| engine.drop_media_packets(count))
            }
            Request::TestEndAudio {} => {
                if !self.flags.test_hooks {
                    return self.error("test_end_audio is refused without --test-hooks");
                }
                if self.engine.is_none() {
                    return self.error("test_end_audio before opened");
                }
                if !self.audio_running {
                    return self.error("test_end_audio: no audio is running");
                }
                // The engine ends it as a failed source, which says `audio_error`.
                self.audio_running = false;
                self.with_engine("test_end_audio", |engine| engine.fail_audio("test: audio ended"))
            }
            Request::Close {} => self.finish("close", 0),
        }
    }

    /// Tells the voice where a call's pictures go, when `hello` said `video`.
    #[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
    fn pictures(&mut self, hello: Option<voice_protocol::VideoHello>) {
        let (channel, epoch) = (self.frame_channel.clone(), self.started_at);
        self.voice.set_pictures(hello.map(|hello| video::Pictures { hello, channel, epoch }));
    }

    #[cfg(not(all(feature = "video", any(target_os = "linux", target_os = "windows"))))]
    fn pictures(&mut self, _hello: Option<voice_protocol::VideoHello>) {}

    /// Whether `capture` or `open` made this a share process.
    fn is_share(&self) -> bool {
        self.capture_tried || self.open_tried
    }

    /// Whether `open_voice` or `open_voice_preview` made this a voice process.
    fn is_voice(&self) -> bool {
        #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
        return self.voice.is_open();
        #[cfg(not(all(feature = "voice", any(target_os = "linux", target_os = "windows"))))]
        false
    }

    /// A voice request: refused in a share process and in a sidecar without voice, as
    /// PROTOCOL.md says ("Voice processes and share processes", "Finding voice").
    fn voice_request(&mut self, name: &'static str, body: Value) -> Next {
        if self.is_share() {
            return self.error(format!("{name}: not in a share process"));
        }
        #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
        {
            let steps = self.voice.request(name, body);
            self.voice_steps(steps)
        }
        #[cfg(not(all(feature = "voice", any(target_os = "linux", target_os = "windows"))))]
        {
            drop(body);
            let message = format!("{name}: this sidecar has no voice");
            if matches!(name, "open_voice" | "open_voice_preview") { self.fatal(message) } else { self.error(message) }
        }
    }

    /// What the voice's sessions and audio tell.
    #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
    fn voice_input(&mut self, input: voice::VoiceInput) -> Next {
        let steps = self.voice.input(input);
        self.voice_steps(steps)
    }

    /// Writes and does what the voice says, in order, until one of them exits.
    #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
    fn voice_steps(&mut self, steps: Vec<voice::Step>) -> Next {
        for step in steps {
            let next = match step {
                voice::Step::Say(message) => self.go_on(Reply::Voice(*message)),
                voice::Step::Refuse { message, sink } => {
                    tracing::warn!(%message, sink, "error");
                    self.go_on(Reply::Voice(voice_protocol::Message::Error { message, fatal: false, sink }))
                }
                voice::Step::Fatal(message) => self.fatal(message),
                voice::Step::Finish(reason, code) => self.finish(reason, code),
            };
            if let Next::Exit(code) = next {
                return Next::Exit(code);
            }
        }
        Next::Continue
    }

    /// Runs request `name` on the opened engine. Before `opened`, or when `call` fails, an error
    /// that is not fatal.
    fn with_engine<E: std::fmt::Display>(&mut self, name: &str, call: impl FnOnce(&Engine) -> Result<(), E>) -> Next {
        let Some(engine) = self.engine.as_ref() else {
            return self.error(format!("{name} before opened"));
        };
        match call(engine) {
            Ok(()) => Next::Continue,
            Err(e) => self.error(format!("{name}: {e}")),
        }
    }

    fn open(&mut self, open: protocol::Open) -> Next {
        if self.open_tried {
            return self.error("one open per process");
        }
        self.open_tried = true;

        if open.e2ee.is_none() && !self.flags.insecure_plain {
            return self.fatal("open: e2ee null is refused without --insecure-plain");
        }
        let codec = open.video.codec.to_engine();
        // No AV1 on Windows, whatever the source.
        if codec == VideoCodec::Av1 && cfg!(target_os = "windows") {
            return self.fatal(format!("open: {} is not supported on Windows, only H264", codec.name()));
        }
        // The audio asked for, when this sidecar can have it; the engine then says whether the
        // router takes it. Audio that cannot be had is never fatal: `opened` says why and the video
        // opens without it. The tone and the pattern's flash keep to one epoch. Its system time is
        // read beside it, for a test to put the epoch on its own clock.
        let epoch_unix_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
        let epoch = Instant::now();
        let (audio_params, audio_source, audio_refused, flash) = match open.audio.map(|asked| self.audio_source_for(asked, epoch)) {
            None => (None, None, None, None),
            Some(Ok((audio, source))) => (Some(audio.params), Some(source), None, (audio.mode == AudioMode::Tone).then_some(epoch)),
            Some(Err(why)) => {
                tracing::warn!(%why, "no audio, the video opens without it");
                (None, None, Some(why), None)
            }
        };
        // Only the pattern and the screen have a picture to preview, and an encoder.
        let (preview_refused, source_kind) = match &open.source {
            SourceSpec::File { .. } => (Some("the file source has no picture to preview"), SourceKind::Bitstream("file")),
            SourceSpec::Synthetic { .. } => (Some("the synthetic source has no picture to preview"), SourceKind::Bitstream("synthetic")),
            SourceSpec::Pattern(_) | SourceSpec::Screen(_) => (None, SourceKind::Encoder),
        };
        let mut source: Box<dyn Source> = match open.source {
            // Annex-B for H264, IVF for AV1.
            SourceSpec::File { path, fps } => match FileSource::open_for(&path, fps, codec) {
                Ok(source) => Box::new(source),
                Err(e) => return self.fatal(format!("open: source: {e}")),
            },
            SourceSpec::Synthetic { fps } => {
                if !self.flags.test_hooks {
                    return self.fatal("open: the synthetic source is refused without --test-hooks");
                }
                if open.e2ee.is_some() {
                    return self.fatal("open: the synthetic source is only sent unencrypted");
                }
                if codec == VideoCodec::Av1 {
                    return self.fatal("open: the synthetic source is H264 only");
                }
                match SyntheticSource::new(fps) {
                    Ok(source) => Box::new(source),
                    Err(e) => return self.fatal(format!("open: source: {e}")),
                }
            }
            SourceSpec::Pattern(pattern) => match pattern_source(&pattern, open.video.max_bitrate, codec, flash) {
                Ok(source) => source,
                Err(e) => return self.fatal(format!("open: source: {e}")),
            },
            SourceSpec::Screen(screen) => {
                let capture = match (&self.capture, self.capture_ready) {
                    (Some(capture), true) => capture,
                    _ => return self.fatal("open: the screen source needs capture_ready first"),
                };
                match screen_source(capture, &screen, open.video.max_bitrate, codec) {
                    Ok(source) => source,
                    Err(e) => return self.fatal(format!("open: source: {e}")),
                }
            }
        };
        // What gives way first on a tight link.
        source.set_degrade(open.video.degrade.to_engine());
        let e2ee = match open.e2ee.as_ref().map(protocol::E2ee::to_params).transpose() {
            Ok(e2ee) => e2ee,
            Err(e) => return self.fatal(format!("open: e2ee: {e}")),
        };
        let params = OpenParams {
            router_rtp_capabilities: open.router_rtp_capabilities,
            transport: open.transport,
            e2ee,
            video: open.video.to_params(),
            audio: audio_params,
        };
        // Made nothing until asked, on Linux and Windows.
        let preview = preview_refused.is_none()
            .then(|| preview(self.inputs.clone()))
            .filter(|preview| source.attach_preview(preview.clone()));
        let (engine, opened, events) = match Engine::open(params) {
            Ok(result) => result,
            Err(e) => return self.fatal(format!("open: {e}")),
        };
        self.preview = preview;
        self.preview_refused = preview_refused;
        self.engine = Some(engine);
        self.source = Some(source);
        // Started with the video, when the engine took the audio.
        self.audio_source = audio_source.filter(|_| opened.audio_rtp_parameters.is_some());
        self.codec = codec;
        self.source_kind = Some(source_kind);
        forward(events, self.inputs.clone());
        self.go_on(Reply::Opened {
            dtls_parameters: opened.dtls_parameters,
            rtp_parameters: opened.rtp_parameters,
            audio_rtp_parameters: opened.audio_rtp_parameters,
            audio_error: audio_refused.or(opened.audio_error),
            // Only the tone has an epoch, and only under the test hooks.
            tone_epoch_unix_ms: flash.map(|_| epoch_unix_ms),
        })
    }

    /// The source of the audio `asked` for, with what the engine needs, or why this sidecar cannot
    /// have it (`opened.audio_error`). Nothing is captured before `start`.
    fn audio_source_for(&self, asked: Value, epoch: Instant) -> Result<(protocol::Audio, Box<dyn AudioSource>), String> {
        let audio = protocol::Audio::parse(asked)?;
        let source = match audio.mode {
            AudioMode::Tone if !self.flags.test_hooks => return Err("audio: the tone is refused without --test-hooks".into()),
            AudioMode::Tone => tone_source(epoch, Duration::from_millis(audio.delay_ms.into()))?,
            mode => captured_audio_source(mode, &audio.targets, audio.exclude_pid)?,
        };
        Ok((audio, source))
    }

    /// Starts the audio with the video's first `start`, when the open gave it. One that cannot
    /// start ends the audio alone, as the engine's own audio failures do.
    fn start_audio(&mut self) -> Next {
        let (Some(engine), Some(source)) = (self.engine.as_mut(), self.audio_source.take()) else {
            return Next::Continue;
        };
        match engine.start_audio(source) {
            Ok(()) => {
                self.audio_running = true;
                Next::Continue
            }
            Err(e) => {
                let message = format!("audio: {e}");
                tracing::warn!(%message, "audio failed");
                self.go_on(Reply::AudioError { message })
            }
        }
    }

    /// Ends the stream being sent and makes the next in `codec`, answered with `codec_set`; its
    /// frames go after the next `start`. Refused, the session as it was, when the source cannot
    /// make `codec` or the router has no entry for it. Whether the encoder opens in it is known
    /// only at its first frame: `encoder_failed` when it does not.
    fn set_codec(&mut self, codec: VideoCodec) -> Next {
        let (Some(engine), Some(kind)) = (self.engine.as_ref(), self.source_kind) else {
            return self.error("set_codec before opened");
        };
        if let Some(refused) = kind.refuses(self.codec, codec, &self.codecs) {
            return self.error(format!("set_codec: {refused}"));
        }
        match engine.set_codec(codec) {
            Ok(rtp_parameters) => {
                self.codec = codec;
                // Before the first `start` the source starts with this stream.
                self.stream_waiting = self.source.is_none();
                self.go_on(Reply::CodecSet { codec: codec.name(), rtp_parameters })
            }
            Err(e) => self.error(format!("set_codec: {e}")),
        }
    }

    fn engine_event(&mut self, event: Event) -> Next {
        match event {
            Event::IceState(state) => self.go_on(Reply::IceState { state }),
            Event::Connected => self.go_on(Reply::Connected {}),
            Event::KeyFrameRequest(kind) => self.go_on(Reply::KeyFrameRequest { kind }),
            Event::Stats(stats) => self.go_on(Reply::Stats(stats)),
            Event::Error { message, fatal } => self.go_on(Reply::Error { message, fatal }),
            Event::EncoderFailed { codec, message } => self.go_on(Reply::EncoderFailed { codec: codec.name(), message }),
            // The engine has ended the audio and logged why; the video goes on.
            Event::AudioFailed { message } => {
                self.audio_running = false;
                self.audio_source = None;
                self.go_on(Reply::AudioError { message })
            }
            Event::Closed(reason) => {
                // The engine stopped by itself: the transport is gone or a fatal error came first.
                let (reason, code) = match reason {
                    CloseReason::Requested => ("close", 0),
                    CloseReason::Disconnected => ("disconnected", 1),
                    CloseReason::Error => ("error", 1),
                };
                self.finish(reason, code)
            }
            // Only an engine opened for a call gives these, and the sidecar opens none.
            Event::Call(news) => {
                tracing::warn!(?news, "news of a call from an engine that is in none");
                Next::Continue
            }
        }
    }

    fn capture_news(&mut self, news: CaptureNews) -> Next {
        match news {
            CaptureNews::Ready(reply) => {
                self.capture_ready = true;
                self.go_on(reply)
            }
            // The share is off. The host closes the sidecar.
            CaptureNews::Cancelled => self.go_on(Reply::CaptureCancelled {}),
            CaptureNews::Failed(message) => self.fatal(format!("capture: {message}")),
            CaptureNews::Changed { width, height } => self.go_on(Reply::CaptureChanged { width, height }),
            CaptureNews::Ended => self.finish("capture_ended", 0),
        }
    }

    fn preview_news(&mut self, news: PreviewNews) -> Next {
        match news {
            PreviewNews::Picture { width, height, jpeg } => self.go_on(Reply::Preview { width, height, jpeg: protocol::Jpeg(jpeg) }),
            // The preview stopped, the share goes on.
            PreviewNews::Failed(message) => self.error(message),
        }
    }

    /// The JPEG preview. Asking for it stops the stream preview.
    fn jpeg_preview(&mut self, asked: &protocol::Preview) -> Result<(), String> {
        let Some(preview) = &self.preview else {
            return Err("this source has no picture to preview".into());
        };
        preview.request(asked.to_engine()).map_err(|e| e.to_string())?;
        self.jpeg_preview_on = asked.fps > 0;
        self.stream_preview(false)
    }

    /// The stream preview on or off. On, again too, it waits for a key frame and
    /// asks for one; it stops the JPEG preview.
    fn stream_preview(&mut self, on: bool) -> Result<(), String> {
        let Some(engine) = self.engine.as_ref() else {
            return Err("before opened".into());
        };
        if on {
            // A new tap each time: frames of an earlier one still on their way are not written.
            self.stream_generation += 1;
            let tap = stream_preview_tap(self.inputs.clone(), self.preview_in_flight.clone(), self.stream_generation);
            engine.set_stream_preview(Some(tap)).map_err(|e| e.to_string())?;
            self.stream_preview_on = true;
            self.stop_jpeg_preview()?;
        } else if self.stream_preview_on {
            engine.set_stream_preview(None).map_err(|e| e.to_string())?;
            self.stream_preview_on = false;
        }
        Ok(())
    }

    fn stop_jpeg_preview(&mut self) -> Result<(), String> {
        if self.jpeg_preview_on
            && let Some(preview) = &self.preview
        {
            // A stop's sizes are not used: the smallest the protocol allows.
            let stop = pylon_media::video::PreviewRequest { fps: 0, max_width: 16, max_height: 16 };
            preview.request(stop).map_err(|e| e.to_string())?;
            self.jpeg_preview_on = false;
        }
        Ok(())
    }

    /// Writes a stream preview frame of tap `generation`, only to stdout. One that
    /// comes after the preview was turned off, or through an earlier tap, is dropped.
    fn preview_frame(&mut self, generation: u64, frame: PreviewFrame) -> Next {
        self.preview_in_flight.fetch_sub(1, Ordering::AcqRel);
        if !self.stream_preview_on || generation != self.stream_generation {
            return Next::Continue;
        }
        self.go_on(Reply::PreviewFrame {
            codec: preview_codec(frame.codec),
            key: frame.key,
            t_ms: frame.t_ms,
            data: protocol::FrameData(STANDARD.encode(&frame.data)),
        })
    }

    fn end_of_input(&mut self) -> Next {
        tracing::info!(started = self.started, "end of input");
        self.finish("end_of_input", 0)
    }
}

/// The codec of a `preview_frame`, in lower case.
fn preview_codec(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "h264",
        VideoCodec::H264High => "h264high",
        VideoCodec::Av1 => "av1",
    }
}

/// Whether this sidecar carries voice: built with the `voice` feature, on Linux or Windows.
const VOICE: bool = cfg!(all(feature = "voice", any(target_os = "linux", target_os = "windows")));

/// The name of a request only a share process takes.
fn share_only(request: &Request) -> Option<&'static str> {
    match request {
        Request::Capture(_) => Some("capture"),
        Request::Open(_) => Some("open"),
        Request::SetMaxBitrate { .. } => Some("set_max_bitrate"),
        Request::SetCodec { .. } => Some("set_codec"),
        Request::Preview(_) => Some("preview"),
        Request::TestDropMedia { .. } => Some("test_drop_media"),
        Request::TestEndAudio {} => Some("test_end_audio"),
        _ => None,
    }
}

/// What `hello.codecs` says: H264 always, H264High after it and AV1 after that when this build on
/// this machine encodes them.
fn hello_codecs() -> Vec<&'static str> {
    let mut codecs = vec![VideoCodec::H264.name()];
    if pylon_media::video::h264_high_encode_available() {
        codecs.push(VideoCodec::H264High.name());
    }
    if pylon_media::video::av1_encode_available() {
        codecs.push(VideoCodec::Av1.name());
    }
    codecs
}

/// The test tone from `epoch` on, each packet pushed `delay` after its capture time, or why there is
/// none in this build.
#[cfg(feature = "audio")]
fn tone_source(epoch: Instant, delay: Duration) -> Result<Box<dyn AudioSource>, String> {
    Ok(Box::new(pylon_media::audio::ToneAudioSource::new(epoch).delayed(delay)))
}

#[cfg(not(feature = "audio"))]
fn tone_source(_epoch: Instant, _delay: Duration) -> Result<Box<dyn AudioSource>, String> {
    Err("audio: the tone needs a sidecar built with the audio feature".into())
}

/// The OS's audio in `mode`, or why there is none in this build or on this system.
#[cfg(feature = "capture")]
fn captured_audio_source(mode: AudioMode, targets: &[String], exclude_pid: Option<u32>) -> Result<Box<dyn AudioSource>, String> {
    let mode = pylon_media::audio::CaptureMode::parse(mode.name(), Some(targets), exclude_pid).map_err(|e| format!("audio: {e}"))?;
    Ok(Box::new(pylon_media::audio::CapturedAudioSource::new(mode)))
}

#[cfg(not(feature = "capture"))]
fn captured_audio_source(mode: AudioMode, _targets: &[String], _exclude_pid: Option<u32>) -> Result<Box<dyn AudioSource>, String> {
    Err(format!("audio: {} needs a sidecar built with the capture feature", mode.name()))
}

/// The pattern source, flashing from `flash` on when it is given, or why there is none in this
/// build.
#[cfg(all(feature = "encode", any(target_os = "linux", target_os = "windows")))]
fn pattern_source(pattern: &protocol::Pattern, max_bitrate: u64, codec: VideoCodec, flash: Option<Instant>) -> Result<Box<dyn Source>, String> {
    let kind = match pattern.kind {
        protocol::PatternKind::Screen => pylon_media::video::PatternKind::Screen,
        protocol::PatternKind::Stress => pylon_media::video::PatternKind::Stress,
    };
    pylon_media::video::pattern_source(pattern.width, pattern.height, pattern.fps, pattern.still, kind, max_bitrate, codec, flash)
        .map_err(|e| e.to_string())
}

#[cfg(not(all(feature = "encode", any(target_os = "linux", target_os = "windows"))))]
fn pattern_source(_pattern: &protocol::Pattern, _max_bitrate: u64, _codec: VideoCodec, _flash: Option<Instant>) -> Result<Box<dyn Source>, String> {
    if cfg!(feature = "encode") {
        return Err("the pattern source is not implemented on this system".into());
    }
    Err("the pattern source needs a sidecar built with the encode feature".into())
}

/// Starts the portal's screen capture, its news going into the main loop. The `target` is
/// ignored on Linux: the portal's dialog chooses.
#[cfg(all(feature = "capture", target_os = "linux"))]
fn start_capture(screen: protocol::ScreenCapture, inputs: Sender<Input>) -> Result<ScreenCapture, String> {
    let send = callback_sender(inputs);
    ScreenCapture::start(screen.restore_token, screen.max_fps, move |event| {
        let news = match event {
            CaptureEvent::Ready(info) => CaptureNews::Ready(Reply::CaptureReady {
                width: info.width,
                height: info.height,
                format: Some(pylon_media::video::capture::fourcc_text(info.fourcc)),
                modifier: info.modifier.map(|m| format!("{m:#018x}")),
                dmabuf: info.dmabuf,
                restore_token: info.restore_token,
            }),
            CaptureEvent::Cancelled => CaptureNews::Cancelled,
            CaptureEvent::Failed(message) => CaptureNews::Failed(message),
            CaptureEvent::Changed { width, height } => CaptureNews::Changed { width, height },
            CaptureEvent::Ended => CaptureNews::Ended,
        };
        send(Input::Capture(news));
    })
    .map_err(|e| e.to_string())
}

/// Starts Windows Graphics Capture of the target the host named (the primary monitor when none),
/// its news going into the main loop. `restore_token` is ignored here.
#[cfg(all(feature = "capture", target_os = "windows"))]
fn start_capture(screen: protocol::ScreenCapture, inputs: Sender<Input>) -> Result<ScreenCapture, String> {
    use pylon_media::video::capture::CaptureTarget;
    let target = screen.target.map(|target| match target {
        protocol::CaptureTarget::Window(handle) => CaptureTarget::Window(handle),
        protocol::CaptureTarget::Monitor { x, y } => CaptureTarget::Monitor { x, y },
    });
    let send = callback_sender(inputs);
    ScreenCapture::start_on_any_adapter(target, screen.max_fps, move |event| {
        let news = match event {
            CaptureEvent::Ready(info) => CaptureNews::Ready(Reply::CaptureReady {
                width: info.width,
                height: info.height,
                format: None,
                modifier: None,
                dmabuf: false,
                restore_token: None,
            }),
            CaptureEvent::Failed(message) => CaptureNews::Failed(message),
            CaptureEvent::Changed { width, height } => CaptureNews::Changed { width, height },
            CaptureEvent::Ended => CaptureNews::Ended,
        };
        send(Input::Capture(news));
    })
    .map_err(|e| e.to_string())
}

#[cfg(not(all(feature = "capture", any(target_os = "linux", target_os = "windows"))))]
fn start_capture(_screen: protocol::ScreenCapture, _inputs: Sender<Input>) -> Result<ScreenCapture, String> {
    if cfg!(feature = "capture") {
        return Err("screen capture is not implemented on this system".into());
    }
    Err("screen capture needs a sidecar built with the capture feature".into())
}

/// The screen source over a ready capture.
#[cfg(all(feature = "capture", target_os = "linux"))]
fn screen_source(capture: &ScreenCapture, screen: &protocol::Screen, max_bitrate: u64, codec: VideoCodec) -> Result<Box<dyn Source>, String> {
    pylon_media::video::capture::capture_source(capture, screen.fps, screen.max_width, screen.max_height, max_bitrate, codec)
        .map_err(|e| e.to_string())
}

/// The screen source over a ready capture, falling back to software encoding on GPUs without a
/// hardware encoder.
#[cfg(all(feature = "capture", target_os = "windows"))]
fn screen_source(capture: &ScreenCapture, screen: &protocol::Screen, max_bitrate: u64, codec: VideoCodec) -> Result<Box<dyn Source>, String> {
    use pylon_media::video::{EncoderChoice, share_source};
    match share_source(capture, screen.fps, screen.max_width, screen.max_height, max_bitrate, codec, EncoderChoice::Hardware) {
        Ok(source) => Ok(source),
        Err(error) => {
            tracing::warn!(%error, codec = codec.name(), "no hardware encoder for screen share, falling back to software");
            share_source(capture, screen.fps, screen.max_width, screen.max_height, max_bitrate, codec, EncoderChoice::Software)
                .map_err(|e| e.to_string())
        }
    }
}

#[cfg(not(all(feature = "capture", any(target_os = "linux", target_os = "windows"))))]
fn screen_source(_capture: &ScreenCapture, _screen: &protocol::Screen, _max_bitrate: u64, _codec: VideoCodec) -> Result<Box<dyn Source>, String> {
    if cfg!(feature = "capture") {
        return Err("the screen source is not implemented on this system".into());
    }
    Err("the screen source needs a sidecar built with the capture feature".into())
}

/// A preview whose pictures (as base64, made on the preview's own thread) and failures go into
/// the main loop, and from there only to stdout.
fn preview(inputs: Sender<Input>) -> Arc<Preview> {
    let send = callback_sender(inputs);
    Preview::new(move |event| {
        let news = match event {
            PreviewEvent::Picture(picture) => PreviewNews::Picture {
                width: picture.width,
                height: picture.height,
                jpeg: STANDARD.encode(&picture.jpeg),
            },
            PreviewEvent::Failed(message) => PreviewNews::Failed(message),
        };
        send(Input::Preview(news));
    })
}

/// Sends into the main loop from a callback that must be `Sync`. A send that fails is dropped.
fn callback_sender(inputs: Sender<Input>) -> impl Fn(Input) + Send + Sync + 'static {
    move |input| {
        let _ = inputs.send(input);
    }
}

/// The stream preview's tap: frames go into the main loop, and from there only to
/// stdout. While `PREVIEW_FRAMES_IN_FLIGHT` wait there, the main loop's writes are not keeping up
/// and a frame is not taken (the engine then waits for a key frame and asks for one). Its frames
/// carry its `generation`.
fn stream_preview_tap(inputs: Sender<Input>, in_flight: Arc<AtomicUsize>, generation: u64) -> PreviewTap {
    Box::new(move |frame| {
        if in_flight.fetch_add(1, Ordering::AcqRel) >= PREVIEW_FRAMES_IN_FLIGHT {
            in_flight.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        if inputs.send(Input::PreviewFrame(generation, frame)).is_err() {
            in_flight.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        true
    })
}

/// Moves the engine's events into the main loop. Events that end without `Closed` mean the
/// engine's thread is gone, which closes the engine as an error.
fn forward(events: Receiver<Event>, inputs: Sender<Input>) {
    std::thread::spawn(move || forward_events(events, inputs));
}

fn forward_events(events: Receiver<Event>, inputs: Sender<Input>) {
    for event in events {
        let closed = matches!(event, Event::Closed(_));
        if inputs.send(Input::Engine(event)).is_err() || closed {
            return;
        }
    }
    let message = "the engine's thread ended without closing".to_string();
    tracing::error!(%message, "engine");
    let _ = inputs.send(Input::Engine(Event::Error { message, fatal: true }));
    let _ = inputs.send(Input::Engine(Event::Closed(CloseReason::Error)));
}

/// Calls `end` with `code` after `after`, on a thread of its own.
fn arm_watchdog(after: Duration, code: i32, end: impl FnOnce(i32) + Send + 'static) {
    let armed = std::thread::Builder::new().name("pylon-media-host exit".into()).spawn(move || {
        std::thread::sleep(after);
        end(code);
    });
    if let Err(error) = armed {
        tracing::error!(%error, "exit watchdog");
    }
}

/// Ends the process now, without exit handlers that a hung thread could block.
fn hard_exit(code: i32) {
    eprintln!("pylon-media-host: exit did not finish within {} s, ending the process", EXIT_WATCHDOG.as_secs());
    // SAFETY: _exit has no preconditions and does not return.
    #[cfg(unix)]
    unsafe {
        libc::_exit(code)
    }
    // Not the C runtime's `_exit`, which takes its exit lock and calls `ExitProcess` here.
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // SAFETY: the current process's pseudo handle is always valid.
        if let Err(error) = unsafe { TerminateProcess(GetCurrentProcess(), code as u32) } {
            eprintln!("pylon-media-host: TerminateProcess: {error}");
        }
        // Never return from a hard exit. `abort` waits on nothing either, the code is lost.
        std::process::abort()
    }
}

/// Reads stdin line by line. End of input or a read error both mean the host is gone.
fn read_stdin(inputs: Sender<Input>) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match stdin.read_until(b'\n', &mut buffer) {
                Ok(0) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buffer).into_owned();
                    if inputs.send(Input::Line(line)).is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    tracing::error!(error = %e, "stdin");
                    break;
                }
            }
        }
        let _ = inputs.send(Input::EndOfInput);
    });
}

fn write_stdout(line: &str) -> bool {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").and_then(|()| out.flush()).is_ok()
}

fn usage() -> ! {
    eprintln!("usage: pylon-media-host [--insecure-plain] [--test-hooks]");
    std::process::exit(2);
}

fn main() {
    let mut flags = Flags::default();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--insecure-plain" => flags.insecure_plain = true,
            "--test-hooks" => flags.test_hooks = true,
            _ => usage(),
        }
    }

    let filter = std::env::var("PYLON_MEDIA_LOG").unwrap_or_else(|_| "info".into());
    let filter = tracing_subscriber::EnvFilter::try_new(&filter).unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(filter)
        .init();
    pylon_media::memory::return_large_blocks_to_the_system();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        crypto = pylon_media::CRYPTO_BACKEND,
        insecure_plain = flags.insecure_plain,
        test_hooks = flags.test_hooks,
        "pylon-media-host"
    );
    // Window and monitor sizes and points in physical pixels.
    #[cfg(all(feature = "capture", target_os = "windows"))]
    pylon_media::video::capture::make_dpi_aware();
    // The Windows Runtime for as long as the sidecar lives, so that no capture object outlives it.
    #[cfg(all(feature = "capture", target_os = "windows"))]
    pylon_media::video::capture::init_runtime();
    // Priority without elevation, a no-op off Windows.
    pylon_media::priority::process();

    // The loop runs on a thread of its own with a stack that is enough: opening the voice builds
    // its processing chain on it, which in a debug build takes more than the megabyte Windows
    // gives the main thread.
    let looping = std::thread::Builder::new().name("pylon-media-host main loop".into()).stack_size(LOOP_STACK).spawn(move || run(flags));
    let code = match looping.map(std::thread::JoinHandle::join) {
        Ok(Ok(code)) => code,
        Ok(Err(_)) => 101,
        Err(error) => {
            eprintln!("pylon-media-host: no thread for the main loop: {error}");
            1
        }
    };
    std::process::exit(code);
}

/// The stack of the thread the requests are handled on.
const LOOP_STACK: usize = 16 << 20;

/// Reads the lines and everything the sessions tell, handles each in turn, until one of them
/// exits: the exit status.
fn run(flags: Flags) -> i32 {
    let (inputs, receiver) = mpsc::channel();
    read_stdin(inputs.clone());
    let mut host = Host::new(flags, write_stdout, inputs);
    host.exit_watchdog = Some(EXIT_WATCHDOG);
    // A test of the protocol that must not touch the GPU says so (PROTOCOL.md, "Test devices").
    if flags.test_hooks && std::env::var("PYLON_MEDIA_TEST_GPU").is_ok_and(|v| v == "none") {
        host.gpu_questions = GpuQuestions::without_the_gpu();
    }
    loop {
        let next = match receiver.recv() {
            Ok(Input::Line(line)) => host.line(&line),
            Ok(Input::Engine(event)) => host.engine_event(event),
            Ok(Input::Capture(news)) => host.capture_news(news),
            Ok(Input::Preview(news)) => host.preview_news(news),
            Ok(Input::PreviewFrame(generation, frame)) => host.preview_frame(generation, frame),
            #[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
            Ok(Input::Voice(input)) => host.voice_input(input),
            Ok(Input::EndOfInput) | Err(_) => host.end_of_input(),
        };
        if let Next::Exit(code) = next {
            break code;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// The lines the host wrote, parsed.
    type Lines = std::rc::Rc<std::cell::RefCell<Vec<Value>>>;

    const HELLO: &str = r#"{"hello": {"protocol": 1}}"#;
    const BOTH_FLAGS: Flags = Flags { insecure_plain: true, test_hooks: true };

    fn make(flags: Flags) -> (Host<impl FnMut(&str) -> bool>, Lines) {
        let lines = Lines::default();
        let sink = lines.clone();
        let write = move |line: &str| {
            sink.borrow_mut().push(serde_json::from_str(line).unwrap());
            true
        };
        let (inputs, _) = mpsc::channel();
        (Host::new(flags, write, inputs), lines)
    }

    /// A host that has answered `hello`, which is `lines[0]`.
    fn greeted(flags: Flags) -> (Host<impl FnMut(&str) -> bool>, Lines) {
        let (mut host, lines) = make(flags);
        host.line(HELLO);
        (host, lines)
    }

    fn testdata_caps() -> Value {
        serde_json::from_str(include_str!("../../pylon-media/testdata/router_rtp_capabilities.json")).unwrap()
    }

    /// An `open` of `source` on `caps` and the test data's transport, sent in the clear in the
    /// default codec.
    fn open_clear(caps: &Value, source: Value) -> Value {
        json!({ "open": {
            "router_rtp_capabilities": caps,
            "transport": serde_json::from_str::<Value>(include_str!("../../pylon-media/testdata/transport.json")).unwrap(),
            "e2ee": null,
            "source": source,
            "video": { "start_bitrate": 1_500_000, "max_bitrate": 8_000_000 },
        }})
    }

    /// An Annex-B file of one IDR slice in the temporary directory, for a file source.
    fn idr_file(stem: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("pylon-media-host-{stem}-{}.h264", std::process::id()));
        std::fs::write(&path, [0, 0, 1, 0x65, 1]).unwrap();
        path
    }

    fn open(e2ee: Value, source: Value) -> String {
        json!({ "open": {
            "router_rtp_capabilities": {},
            "transport": {},
            "e2ee": e2ee,
            "source": source,
            "video": { "start_bitrate": 1_500_000, "max_bitrate": 8_000_000 },
        }})
        .to_string()
    }

    fn e2ee() -> Value {
        json!({ "format": 1, "epoch": 0, "key": "AAECAwQFBgcICQoLDA0ODw==", "kid": 1, "counter": 1, "source": { "tag": 3, "stream_key": "s" } })
    }

    fn exit_code(next: Next) -> Option<i32> {
        match next {
            Next::Exit(code) => Some(code),
            Next::Continue => None,
        }
    }

    #[test]
    fn hello_first_and_protocol_checked() {
        let _serial = serial();
        let (mut host, lines) = make(Flags::default());
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        assert_eq!(lines.borrow()[0]["error"]["fatal"], false);
        assert_eq!(exit_code(host.line(HELLO)), None);
        let sources = if cfg!(all(feature = "capture", any(target_os = "linux", target_os = "windows"))) {
            json!(["file", "pattern", "screen"])
        } else if cfg!(all(feature = "encode", any(target_os = "linux", target_os = "windows"))) {
            json!(["file", "pattern"])
        } else {
            json!(["file"])
        };
        assert_eq!(lines.borrow()[1]["hello"]["sources"], sources);
        // The OS's audio capture where this build has one, nothing else (not the tone).
        let audio_backends = if cfg!(all(feature = "capture", target_os = "linux")) {
            json!(["pipewire"])
        } else if cfg!(all(feature = "capture", target_os = "windows")) {
            json!(["wasapi-process-loopback"])
        } else {
            json!([])
        };
        assert_eq!(lines.borrow()[1]["hello"]["audio_backends"], audio_backends);
        // A test asks the GPU nothing: H264 alone.
        assert_eq!(lines.borrow()[1]["hello"]["codecs"], json!(["H264"]));
        // What the encoder's checks say: H264High and AV1 only where this build on this machine
        // encodes them, in that order.
        let high = pylon_media::video::h264_high_encode_available();
        let av1 = pylon_media::video::av1_encode_available();
        let codecs: Vec<&str> = [Some("H264"), high.then_some("H264High"), av1.then_some("AV1")].into_iter().flatten().collect();
        assert_eq!(hello_codecs(), codecs);
        if !cfg!(feature = "encode") {
            // A build without an encoder.
            assert_eq!(codecs, ["H264"]);
        } else if cfg!(target_os = "windows") {
            // Quick Sync and NVENC both encode High.
            assert_eq!(codecs, ["H264", "H264High"]);
        } else if !cfg!(target_os = "linux") {
            assert_eq!(codecs, ["H264"]);
        }

        let (mut host, lines) = make(Flags { insecure_plain: false, test_hooks: true });
        assert_eq!(exit_code(host.line(r#"{"hello": {"protocol": 2}}"#)), Some(1));
        assert_eq!(lines.borrow()[0]["error"]["fatal"], true);
        assert_eq!(lines.borrow()[1]["closed"]["reason"], "error");
    }

    #[test]
    fn plain_refused_without_flag() {
        let _serial = serial();
        let (mut host, lines) = greeted(Flags { insecure_plain: false, test_hooks: true });
        assert_eq!(exit_code(host.line(&open(Value::Null, json!({ "synthetic": { "fps": 30 } })))), Some(1));
        let lines = lines.borrow();
        assert_eq!(lines[1]["error"]["fatal"], true);
        assert!(lines[1]["error"]["message"].as_str().unwrap().contains("--insecure-plain"));
        assert_eq!(lines[2]["closed"]["reason"], "error");
    }

    #[test]
    fn synthetic_refused_without_flag() {
        let _serial = serial();
        let (mut host, lines) = greeted(Flags { insecure_plain: true, test_hooks: false });
        assert_eq!(exit_code(host.line(&open(Value::Null, json!({ "synthetic": { "fps": 30 } })))), Some(1));
        let lines = lines.borrow();
        assert!(lines[1]["error"]["message"].as_str().unwrap().contains("--test-hooks"));
        assert_eq!(lines[1]["error"]["fatal"], true);
    }

    #[cfg(not(all(feature = "encode", any(target_os = "linux", target_os = "windows"))))]
    #[test]
    fn pattern_refused_without_the_feature() {
        let _serial = serial();
        let (mut host, lines) = greeted(BOTH_FLAGS);
        assert_eq!(lines.borrow()[0]["hello"]["sources"], json!(["file", "synthetic"]));
        let source = json!({ "pattern": { "width": 1920, "height": 1080, "fps": 60 } });
        assert_eq!(exit_code(host.line(&open(Value::Null, source))), Some(1));
        let lines = lines.borrow();
        assert_eq!(lines[1]["error"]["fatal"], true);
        let wanted = if cfg!(feature = "encode") { "not implemented on this system" } else { "encode feature" };
        assert!(lines[1]["error"]["message"].as_str().unwrap().contains(wanted), "{}", lines[1]);
    }

    #[cfg(not(all(feature = "capture", any(target_os = "linux", target_os = "windows"))))]
    #[test]
    fn capture_refused_without_the_feature() {
        let _serial = serial();
        let (mut host, lines) = greeted(Flags::default());
        assert!(!lines.borrow()[0]["hello"]["sources"].as_array().unwrap().contains(&json!("screen")));
        assert_eq!(exit_code(host.line(r#"{"capture": {"screen": {"restore_token": null}}}"#)), Some(1));
        let lines = lines.borrow();
        assert_eq!(lines[1]["error"]["fatal"], true);
        let wanted = if cfg!(feature = "capture") { "not implemented on this system" } else { "capture feature" };
        assert!(lines[1]["error"]["message"].as_str().unwrap().contains(wanted), "{}", lines[1]);
        assert_eq!(lines[2]["closed"]["reason"], "error");
    }

    #[test]
    fn screen_needs_a_ready_capture_and_capture_comes_first() {
        let _serial = serial();
        let (mut host, lines) = greeted(Flags::default());
        let source = json!({ "screen": { "fps": 60, "max_width": 1920, "max_height": 1080 } });
        assert_eq!(exit_code(host.line(&open(e2ee(), source))), Some(1));
        assert!(lines.borrow()[1]["error"]["message"].as_str().unwrap().contains("capture_ready first"), "{}", lines.borrow()[1]);

        // After an open, capture is refused but not fatal.
        let (mut host, lines) = greeted(Flags::default());
        host.open_tried = true;
        assert_eq!(exit_code(host.line(r#"{"capture": {"screen": {}}}"#)), None);
        assert_eq!(lines.borrow()[1]["error"]["message"], "capture must come before open");
        assert_eq!(lines.borrow()[1]["error"]["fatal"], false);
    }

    #[test]
    fn capture_news_is_reported() {
        let _serial = serial();
        let (mut host, lines) = greeted(Flags::default());
        let ready = Reply::CaptureReady {
            width: 1920,
            height: 1080,
            format: Some("XR24".into()),
            modifier: None,
            dmabuf: false,
            restore_token: None,
        };
        assert_eq!(exit_code(host.capture_news(CaptureNews::Ready(ready))), None);
        assert!(host.capture_ready);
        assert_eq!(exit_code(host.capture_news(CaptureNews::Changed { width: 800, height: 600 })), None);
        assert_eq!(exit_code(host.capture_news(CaptureNews::Cancelled)), None);
        assert_eq!(exit_code(host.capture_news(CaptureNews::Ended)), Some(0));
        let lines = lines.borrow();
        assert_eq!(lines[1]["capture_ready"]["width"], 1920);
        assert_eq!(lines[2]["capture_changed"]["height"], 600);
        assert!(lines[3].get("capture_cancelled").is_some());
        assert_eq!(lines[4]["closed"]["reason"], "capture_ended");

        let (mut host, lines) = greeted(Flags::default());
        assert_eq!(exit_code(host.capture_news(CaptureNews::Failed("no portal".into()))), Some(1));
        assert_eq!(lines.borrow()[1]["error"]["fatal"], true);
        assert_eq!(lines.borrow()[1]["error"]["message"], "capture: no portal");
    }

    #[test]
    fn av1_opens_are_checked() {
        let _serial = serial();
        // The synthetic source stays H264.
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let mut line: Value = serde_json::from_str(&open(Value::Null, json!({ "synthetic": { "fps": 30 } }))).unwrap();
        line["open"]["video"]["codec"] = json!("AV1");
        assert_eq!(exit_code(host.line(&line.to_string())), Some(1));
        let wanted = if cfg!(target_os = "windows") { "not supported on Windows" } else { "H264 only" };
        assert!(lines.borrow()[1]["error"]["message"].as_str().unwrap().contains(wanted), "{}", lines.borrow()[1]);

        // A codec the protocol does not know is a failed open.
        let (mut host, lines) = greeted(BOTH_FLAGS);
        line["open"]["video"]["codec"] = json!("VP9");
        assert_eq!(exit_code(host.line(&line.to_string())), Some(1));
        assert_eq!(lines.borrow()[1]["error"]["message"], "open: the fields do not fit the message");

        // An AV1 file source reads IVF: an Annex-B file is refused.
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let path = std::env::temp_dir().join(format!("pylon-media-host-test-{}.ivf", std::process::id()));
        std::fs::write(&path, [0, 0, 1, 0x65, 1]).unwrap();
        let mut line: Value = serde_json::from_str(&open(e2ee(), json!({ "file": { "path": path, "fps": 30 } }))).unwrap();
        line["open"]["video"]["codec"] = json!("AV1");
        let next = host.line(&line.to_string());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), Some(1));
        let wanted = if cfg!(target_os = "windows") { "not supported on Windows" } else { "not an IVF file" };
        assert!(lines.borrow()[1]["error"]["message"].as_str().unwrap().contains(wanted), "{}", lines.borrow()[1]);
    }

    #[test]
    fn h264_high_opens_take_the_routers_high_entry() {
        let _serial = serial();
        let path = idr_file("high");

        // A router with Baseline only: a fatal error that says what is missing.
        let (mut host, lines) = greeted(BOTH_FLAGS);
        assert_eq!(exit_code(host.line(&open_file(&path, "H264High", &testdata_caps()))), Some(1));
        assert!(lines.borrow()[1]["error"]["message"].as_str().unwrap().contains("router has no H264High"), "{}", lines.borrow()[1]);

        // The node's list, High after Baseline: High's entry and RTX, on Windows too.
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let next = host.line(&open_file(&path, "H264High", &router_with_high()));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), None, "{:?}", lines.borrow().last());
        let rtp = lines.borrow()[1]["opened"]["rtp_parameters"].clone();
        assert_eq!(rtp["codecs"][0]["mimeType"], "video/H264");
        assert_eq!(rtp["codecs"][0]["payloadType"], 102);
        assert_eq!(rtp["codecs"][0]["parameters"]["profile-level-id"], "640034");
        assert_eq!(rtp["codecs"][1]["parameters"]["apt"], 102);
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    /// The node's router: the test data's Baseline entry (100, its RTX 101), then High (102, 103).
    fn router_with_high() -> Value {
        let mut caps = testdata_caps();
        let codecs = caps["codecs"].as_array_mut().unwrap();
        let (mut high, mut rtx) = (codecs[0].clone(), codecs[1].clone());
        high["parameters"]["profile-level-id"] = json!("640034");
        high["preferredPayloadType"] = json!(102);
        rtx["parameters"]["apt"] = json!(102);
        rtx["preferredPayloadType"] = json!(103);
        codecs.extend([high, rtx]);
        caps
    }

    /// An `open` of a file source in `codec` on `caps`, sent in the clear.
    fn open_file(path: &std::path::Path, codec: &str, caps: &Value) -> String {
        let mut open = open_clear(caps, json!({ "file": { "path": path, "fps": 30 } }));
        open["open"]["video"]["codec"] = json!(codec);
        open.to_string()
    }

    /// The test data's router with the node's 48 kHz stereo Opus.
    fn router_with_opus() -> Value {
        let mut caps = testdata_caps();
        caps["codecs"].as_array_mut().unwrap().push(json!({
            "kind": "audio",
            "mimeType": "audio/opus",
            "preferredPayloadType": 111,
            "clockRate": 48000,
            "channels": 2,
            "parameters": { "stereo": 1, "useinbandfec": 1, "usedtx": 1, "maxaveragebitrate": 128000, "maxplaybackrate": 48000 },
            "rtcpFeedback": [ { "type": "nack", "parameter": "" }, { "type": "transport-cc", "parameter": "" } ],
        }));
        caps
    }

    /// An `open` of a file source on `caps` in the clear, with `audio` as given (left out for
    /// `None`), and the file.
    fn open_with_audio(stem: &str, caps: &Value, audio: Option<Value>) -> (String, std::path::PathBuf) {
        let path = idr_file(stem);
        let mut open = open_clear(caps, json!({ "file": { "path": path, "fps": 30 } }));
        if let Some(audio) = audio {
            open["open"]["audio"] = audio;
        }
        (open.to_string(), path)
    }

    #[test]
    fn an_open_without_audio_is_answered_as_before() {
        let _serial = serial();
        for audio in [None, Some(Value::Null)] {
            let (mut host, lines) = greeted(BOTH_FLAGS);
            let (open, path) = open_with_audio("no-audio", &router_with_opus(), audio);
            let next = host.line(&open);
            std::fs::remove_file(&path).unwrap();
            assert_eq!(exit_code(next), None, "{:?}", lines.borrow().last());
            let opened = lines.borrow()[1]["opened"].as_object().unwrap().clone();
            assert_eq!(opened.keys().collect::<Vec<_>>(), ["dtls_parameters", "rtp_parameters", "t_ms"]);
            assert!(host.audio_source.is_none());
            assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
            assert_eq!(lines.borrow().len(), 2, "{:?}", lines.borrow().last());
            assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
        }
    }

    #[test]
    fn audio_that_cannot_be_had_is_an_audio_error_in_opened_and_the_video_opens() {
        let _serial = serial();
        let hooks = BOTH_FLAGS;
        let plain = Flags { insecure_plain: true, test_hooks: false };
        let tone = json!({ "mode": "tone" });
        let mut cases = vec![
            (plain, router_with_opus(), tone.clone(), "audio: the tone is refused without --test-hooks".to_string()),
            (hooks, router_with_opus(), json!({ "mode": "mic" }), "audio: the mode is not app, system, system-exclude-self or tone".into()),
            (hooks, router_with_opus(), json!("system"), "audio: the fields do not fit the message".into()),
            (hooks, router_with_opus(), json!({ "mode": "app", "targets": [] }), "audio: app needs at least one target".into()),
            (hooks, router_with_opus(), json!({ "mode": "system", "delay_ms": 29 }), "audio: delay_ms is only for the tone".into()),
            (hooks, router_with_opus(), json!({ "mode": "tone", "delay_ms": 500 }), "audio: delay_ms 500 is not in 0 to 100".into()),
        ];
        // What the build and the system cannot do.
        if cfg!(feature = "audio") {
            // The engine's own: a router without Opus, a bitrate or a packet length it does not take.
            cases.push((hooks, testdata_caps(), tone.clone(), "router has no 48 kHz stereo Opus".into()));
            cases.push((hooks, router_with_opus(), json!({ "mode": "tone", "bitrate": 8000 }), "audio bitrate 8000 is not in 16000 to 510000".into()));
            cases.push((hooks, router_with_opus(), json!({ "mode": "tone", "ptime_ms": 40 }), "audio ptime 40 ms is not 10 or 20".into()));
        } else {
            cases.push((hooks, router_with_opus(), tone.clone(), "audio: the tone needs a sidecar built with the audio feature".into()));
        }
        if !cfg!(feature = "capture") {
            for mode in ["app", "system", "system-exclude-self"] {
                cases.push((hooks, router_with_opus(), json!({ "mode": mode, "targets": ["4321"] }), format!("audio: {mode} needs a sidecar built with the capture feature")));
            }
        } else if !cfg!(any(target_os = "linux", target_os = "windows")) {
            cases.push((hooks, router_with_opus(), json!({ "mode": "system" }), "audio: capture mode 'system' is not supported by this build".into()));
        }
        for (flags, caps, audio, why) in cases {
            let (mut host, lines) = greeted(flags);
            let (open, path) = open_with_audio("audio-refused", &caps, Some(audio.clone()));
            let next = host.line(&open);
            std::fs::remove_file(&path).unwrap();
            // Never fatal: the video opened, the audio says why not.
            assert_eq!(exit_code(next), None, "{audio}: {:?}", lines.borrow().last());
            let opened = lines.borrow()[1]["opened"].clone();
            assert_eq!(opened["audio_error"], why.as_str(), "{audio}");
            assert!(opened.get("audio_rtp_parameters").is_none(), "{audio}: {opened}");
            // The epoch is told whenever the tone was taken, even when the router refused it
            // (the pattern flashes on it); never otherwise.
            let tone_taken = flags.test_hooks && audio["mode"] == "tone" && cfg!(feature = "audio") && !why.starts_with("audio: ");
            assert_eq!(opened.get("tone_epoch_unix_ms").is_some_and(Value::is_f64), tone_taken, "{audio}: {opened}");
            assert!(opened["rtp_parameters"]["encodings"][0]["ssrc"].as_u64().is_some());
            assert!(host.audio_source.is_none());
            // The video starts, and nothing is said of audio.
            assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
            assert_eq!(lines.borrow().len(), 2, "{:?}", lines.borrow().last());
            assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
        }
    }

    #[cfg(feature = "audio")]
    #[test]
    fn the_tone_is_opened_with_the_video_and_started_with_it() {
        let _serial = serial();
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let (open, path) = open_with_audio("tone", &router_with_opus(), Some(json!({ "mode": "tone", "bitrate": 96000, "ptime_ms": 10, "delay_ms": 29 })));
        let unix_ms = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64() * 1000.0;
        let before = unix_ms();
        let next = host.line(&open);
        let after = unix_ms();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), None, "{:?}", lines.borrow().last());
        let opened = lines.borrow()[1]["opened"].clone();
        assert!(opened.get("audio_error").is_none(), "{opened}");
        // The epoch on the system clock, taken while the open was handled, with its fraction.
        let epoch = opened["tone_epoch_unix_ms"].as_f64().expect("the tone's epoch");
        assert!(before <= epoch && epoch <= after, "{before} {epoch} {after}");
        let audio = &opened["audio_rtp_parameters"];
        assert_eq!(audio["mid"], "a0");
        assert_eq!(audio["codecs"][0]["mimeType"], "audio/opus");
        assert_eq!(audio["codecs"][0]["parameters"]["maxaveragebitrate"], 96_000);
        assert_eq!(audio["codecs"][0]["parameters"]["ptime"], 10);
        // One CNAME for the video and the audio.
        assert_eq!(audio["rtcp"]["cname"], opened["rtp_parameters"]["rtcp"]["cname"]);
        assert!(host.audio_source.is_some());
        // The first `start` starts both; nothing more is said.
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        assert!(host.audio_source.is_none());
        assert_eq!(lines.borrow().len(), 2, "{:?}", lines.borrow().last());
        // A codec change and its start leave the audio as it is.
        assert_eq!(exit_code(host.line(r#"{"set_codec": {"codec": "H264"}}"#)), None);
        assert_eq!(lines.borrow()[2]["codec_set"]["rtp_parameters"]["rtcp"]["cname"], audio["rtcp"]["cname"]);
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        assert_eq!(lines.borrow().len(), 3, "{:?}", lines.borrow().last());
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    /// Opened, never started: nothing is captured before `start`.
    #[cfg(all(feature = "capture", any(target_os = "linux", target_os = "windows")))]
    #[test]
    fn the_os_audio_modes_are_opened_with_the_video() {
        let _serial = serial();
        for audio in [
            json!({ "mode": "app", "targets": ["4321"] }),
            json!({ "mode": "system" }),
            json!({ "mode": "system-exclude-self", "exclude_pid": 4210 }),
            json!({ "mode": "system-exclude-self" }),
        ] {
            let (mut host, lines) = greeted(Flags::default());
            let mut open: Value = serde_json::from_str(&open_with_audio("os-audio", &router_with_opus(), Some(audio.clone())).0).unwrap();
            // As the app sends it: encrypted, bound to the stream.
            open["open"]["e2ee"] = e2ee();
            let path = std::path::PathBuf::from(open["open"]["source"]["file"]["path"].as_str().unwrap());
            let next = host.line(&open.to_string());
            std::fs::remove_file(&path).unwrap();
            assert_eq!(exit_code(next), None, "{audio}: {:?}", lines.borrow().last());
            let opened = lines.borrow()[1]["opened"].clone();
            assert!(opened.get("audio_error").is_none(), "{audio}: {opened}");
            assert_eq!(opened["audio_rtp_parameters"]["mid"], "a0", "{audio}");
            // Only the tone has an epoch to tell.
            assert!(opened.get("tone_epoch_unix_ms").is_none(), "{audio}: {opened}");
            assert!(host.audio_source.is_some());
            assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
        }
    }

    const TEST_END_AUDIO: &str = r#"{"test_end_audio": {}}"#;

    #[test]
    fn ending_the_audio_is_a_test_hook_for_running_audio_only() {
        let _serial = serial();
        // Without the flag, refused as test_drop_media is, not fatal.
        let (mut host, lines) = greeted(Flags { insecure_plain: true, test_hooks: false });
        assert_eq!(exit_code(host.line(TEST_END_AUDIO)), None);
        assert_eq!(lines.borrow()[1]["error"]["message"], "test_end_audio is refused without --test-hooks");
        assert_eq!(lines.borrow()[1]["error"]["fatal"], false);

        // With it: before opened, and opened without audio.
        let (mut host, lines) = greeted(BOTH_FLAGS);
        assert_eq!(exit_code(host.line(TEST_END_AUDIO)), None);
        assert_eq!(lines.borrow()[1]["error"]["message"], "test_end_audio before opened");
        let (open, path) = open_with_audio("end-audio-none", &router_with_opus(), None);
        let next = host.line(&open);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), None, "{:?}", lines.borrow().last());
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        assert_eq!(exit_code(host.line(TEST_END_AUDIO)), None);
        assert_eq!(lines.borrow()[3]["error"], json!({"message": "test_end_audio: no audio is running", "fatal": false, "t_ms": lines.borrow()[3]["error"]["t_ms"]}));
        assert!(host.engine.is_some());
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    #[cfg(feature = "audio")]
    #[test]
    fn ending_the_running_audio_goes_through_the_engine_and_once() {
        let _serial = serial();
        // The host's inputs kept, for the engine's own events.
        let lines = Lines::default();
        let sink = lines.clone();
        let write = move |line: &str| {
            sink.borrow_mut().push(serde_json::from_str(line).unwrap());
            true
        };
        let (inputs, engine_inputs) = mpsc::channel();
        let mut host = Host::new(BOTH_FLAGS, write, inputs);
        host.line(HELLO);
        let (open, path) = open_with_audio("end-audio", &router_with_opus(), Some(json!({ "mode": "tone" })));
        let next = host.line(&open);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), None, "{:?}", lines.borrow().last());
        assert!(lines.borrow()[1]["opened"].get("audio_rtp_parameters").is_some());
        // Not running before `start`.
        assert_eq!(exit_code(host.line(TEST_END_AUDIO)), None);
        assert_eq!(lines.borrow()[2]["error"]["message"], "test_end_audio: no audio is running");
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        // Handed to the engine: no answer here, the engine's `audio_error` follows.
        assert_eq!(exit_code(host.line(TEST_END_AUDIO)), None);
        assert_eq!(lines.borrow().len(), 3, "{:?}", lines.borrow().last());
        // Once.
        assert_eq!(exit_code(host.line(TEST_END_AUDIO)), None);
        assert_eq!(lines.borrow()[3]["error"]["message"], "test_end_audio: no audio is running");
        // The engine ends the audio and says so itself; the host passes that on as it comes.
        let deadline = Instant::now() + Duration::from_secs(5);
        let failed = loop {
            match engine_inputs.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Input::Engine(event @ Event::AudioFailed { .. })) => break event,
                Ok(Input::Engine(Event::Closed(reason))) => panic!("closed: {reason:?}"),
                Ok(_) => {}
                Err(error) => panic!("the engine did not end the audio: {error}"),
            }
        };
        assert_eq!(failed, Event::AudioFailed { message: "test: audio ended".into() });
        assert_eq!(exit_code(host.engine_event(failed)), None);
        assert_eq!(lines.borrow()[4]["audio_error"]["message"], "test: audio ended");
        // Only once.
        std::thread::sleep(Duration::from_millis(100));
        assert!(!engine_inputs.try_iter().any(|input| matches!(input, Input::Engine(Event::AudioFailed { .. }))));
        assert_eq!(exit_code(host.line(TEST_END_AUDIO)), None);
        assert_eq!(lines.borrow()[5]["error"]["message"], "test_end_audio: no audio is running");
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    #[test]
    fn an_audio_failure_is_reported_and_the_share_goes_on() {
        let _serial = serial();
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let (open, path) = open_with_audio("audio-failed", &router_with_opus(), None);
        let next = host.line(&open);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), None, "{:?}", lines.borrow().last());
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        // As the engine reports it.
        let failed = Event::AudioFailed { message: "audio capture: pipewire connect: Creation failed".into() };
        assert_eq!(exit_code(host.engine_event(failed)), None);
        let line = lines.borrow()[2].clone();
        assert_eq!(line["audio_error"]["message"], "audio capture: pipewire connect: Creation failed");
        assert_eq!(line["audio_error"].as_object().unwrap().keys().collect::<Vec<_>>(), ["message", "t_ms"]);
        assert!(host.engine.is_some());
        assert_eq!(exit_code(host.line(r#"{"set_max_bitrate": {"bps": 4000000}}"#)), None);
        assert_eq!(lines.borrow().len(), 3, "{:?}", lines.borrow().last());
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    #[test]
    fn set_codec_before_opened_or_unparsed_is_refused_and_not_fatal() {
        let _serial = serial();
        let (mut host, lines) = greeted(BOTH_FLAGS);
        assert_eq!(exit_code(host.line(r#"{"set_codec": {"codec": "H264"}}"#)), None);
        assert_eq!(exit_code(host.line(r#"{"set_codec": {"codec": "VP9"}}"#)), None);
        assert_eq!(exit_code(host.line(r#"{"set_codec": {}}"#)), None);
        let lines = lines.borrow();
        assert_eq!(lines[1]["error"], json!({"message": "set_codec before opened", "fatal": false, "t_ms": lines[1]["error"]["t_ms"]}));
        assert_eq!(lines[2]["error"]["message"], "set_codec: the fields do not fit the message");
        assert_eq!(lines[2]["error"]["fatal"], false);
        assert_eq!(lines[3]["error"]["message"], "set_codec: missing field `codec`");
    }

    #[test]
    fn a_codec_change_answers_the_next_streams_rtp_parameters_and_waits_for_start() {
        let _serial = serial();
        let path = idr_file("set-codec");
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let next = host.line(&open_file(&path, "H264High", &router_with_high()));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), None, "{:?}", lines.borrow().last());
        let opened = lines.borrow()[1]["opened"]["rtp_parameters"].clone();
        assert_eq!((opened["mid"].clone(), opened["codecs"][0]["payloadType"].clone()), (json!("0"), json!(102)));
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);

        // High to Baseline: the Baseline entry, new SSRCs, the next mid.
        assert_eq!(exit_code(host.line(r#"{"set_codec": {"codec": "H264"}}"#)), None);
        let set = lines.borrow()[2]["codec_set"].clone();
        assert_eq!(set["codec"], "H264");
        let rtp = &set["rtp_parameters"];
        assert_eq!(rtp["mid"], "1");
        assert_eq!(rtp["codecs"][0]["mimeType"], "video/H264");
        assert_eq!(rtp["codecs"][0]["payloadType"], 100);
        assert_eq!(rtp["codecs"][0]["parameters"]["profile-level-id"], "420034");
        assert_eq!(rtp["codecs"][1]["parameters"]["apt"], 100);
        assert_eq!(rtp["codecs"][1]["payloadType"], 101);
        assert_ne!(rtp["encodings"][0]["ssrc"], opened["encodings"][0]["ssrc"]);
        assert_ne!(rtp["encodings"][0]["rtx"]["ssrc"], opened["encodings"][0]["rtx"]["ssrc"]);
        // Of the shape `opened` carries.
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(rtp), keys(&opened));
        // The new stream's start, once; a second is refused.
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        assert_eq!(lines.borrow().len(), 3, "{:?}", lines.borrow().last());
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        assert_eq!(lines.borrow()[3]["error"]["message"], "already started");

        // The file is Annex-B: never AV1. Refused, the session goes on.
        assert_eq!(exit_code(host.line(r#"{"set_codec": {"codec": "AV1"}}"#)), None);
        assert_eq!(lines.borrow()[4]["error"]["message"], "set_codec: the file source sends its H264 as it is, it cannot change to AV1");
        assert_eq!(lines.borrow()[4]["error"]["fatal"], false);
        // And back to High.
        assert_eq!(exit_code(host.line(r#"{"set_codec": {"codec": "H264High"}}"#)), None);
        assert_eq!(lines.borrow()[5]["codec_set"]["rtp_parameters"]["mid"], "2");
        assert_eq!(lines.borrow()[5]["codec_set"]["rtp_parameters"]["codecs"][0]["payloadType"], 102);
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    #[test]
    fn a_codec_the_router_lacks_is_refused_and_the_session_goes_on() {
        let _serial = serial();
        let path = idr_file("set-codec-lacks");
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let next = host.line(&open_file(&path, "H264", &testdata_caps()));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), None, "{:?}", lines.borrow().last());
        // Before `start`: the stream the source starts with.
        assert_eq!(exit_code(host.line(r#"{"set_codec": {"codec": "H264High"}}"#)), None);
        let refused = lines.borrow()[2]["error"].clone();
        assert_eq!(refused["fatal"], false);
        assert!(refused["message"].as_str().unwrap().starts_with("set_codec: invalid parameters: router has no H264High"), "{refused}");
        assert!(host.engine.is_some() && host.source.is_some());
        assert_eq!(exit_code(host.line(r#"{"set_codec": {"codec": "H264"}}"#)), None);
        assert_eq!(lines.borrow()[3]["codec_set"]["rtp_parameters"]["mid"], "1");
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        assert_eq!(lines.borrow()[4]["error"]["message"], "already started");
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    #[test]
    fn an_encoder_that_did_not_open_is_reported_and_a_codec_change_follows() {
        let _serial = serial();
        let path = idr_file("encoder-failed");
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let next = host.line(&open_file(&path, "H264High", &router_with_high()));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), None, "{:?}", lines.borrow().last());
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        // As the engine reports it: not fatal, the process goes on.
        let failed = Event::EncoderFailed { codec: VideoCodec::H264High, message: "open h264_vaapi: Invalid argument".into() };
        assert_eq!(exit_code(host.engine_event(failed)), None);
        assert_eq!(lines.borrow()[2]["encoder_failed"]["codec"], "H264High");
        assert_eq!(lines.borrow()[2]["encoder_failed"]["message"], "open h264_vaapi: Invalid argument");
        assert!(host.engine.is_some());
        assert_eq!(exit_code(host.line(r#"{"set_codec": {"codec": "H264"}}"#)), None);
        assert_eq!(lines.borrow()[3]["codec_set"]["codec"], "H264");
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        assert_eq!(lines.borrow().len(), 4, "{:?}", lines.borrow().last());
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    #[test]
    fn an_encoder_source_changes_only_to_a_codec_hello_lists() {
        for codecs in [vec!["H264"], vec!["H264", "H264High"], vec!["H264", "H264High", "AV1"]] {
            for codec in [VideoCodec::H264, VideoCodec::H264High, VideoCodec::Av1] {
                let refused = SourceKind::Encoder.refuses(VideoCodec::H264, codec, &codecs);
                assert_eq!(refused.is_none(), codecs.contains(&codec.name()), "{codec:?}: {refused:?}");
            }
        }
        let file = SourceKind::Bitstream("file");
        assert_eq!(file.refuses(VideoCodec::H264High, VideoCodec::H264, &["H264"]), None);
        assert_eq!(file.refuses(VideoCodec::Av1, VideoCodec::Av1, &["H264"]), None);
        assert!(file.refuses(VideoCodec::Av1, VideoCodec::H264, &["H264", "AV1"]).is_some());
    }

    #[test]
    fn preview_is_refused_before_open_and_for_sources_without_a_picture() {
        let _serial = serial();
        const PREVIEW: &str = r#"{"preview": {"fps": 5, "max_width": 480, "max_height": 270}}"#;
        let path = idr_file("preview");
        for (source, name) in [(json!({ "synthetic": { "fps": 30 } }), "synthetic"), (json!({ "file": { "path": path, "fps": 30 } }), "file")] {
            let (mut host, lines) = greeted(BOTH_FLAGS);
            assert_eq!(exit_code(host.line(PREVIEW)), None);
            assert_eq!(lines.borrow()[1]["error"]["message"], "preview before opened");
            assert_eq!(lines.borrow()[1]["error"]["fatal"], false);
            let open = open_clear(&testdata_caps(), source);
            assert_eq!(exit_code(host.line(&open.to_string())), None);
            assert!(lines.borrow()[2].get("opened").is_some(), "{}", lines.borrow()[2]);
            // Not fatal, and the session goes on.
            assert_eq!(exit_code(host.line(PREVIEW)), None);
            let wanted = format!("preview: the {name} source has no picture to preview");
            assert_eq!(lines.borrow()[3]["error"]["message"], wanted.as_str());
            assert_eq!(lines.borrow()[3]["error"]["fatal"], false);
            // The stream preview the same.
            assert_eq!(exit_code(host.line(STREAM)), None);
            assert_eq!(lines.borrow()[4]["error"]["message"], wanted.as_str());
            assert!(!host.stream_preview_on);
            assert!(host.engine.is_some());
            assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
        }
        std::fs::remove_file(&path).unwrap();
    }

    const STREAM: &str = r#"{"preview": {"fps": 10, "max_width": 1280, "max_height": 720, "mode": "stream"}}"#;

    #[test]
    fn the_stream_preview_writes_frames_only_while_on_and_never_waits() {
        let _serial = serial();
        let path = idr_file("stream");
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let open = open_clear(&testdata_caps(), json!({ "file": { "path": path, "fps": 30 } }));
        assert_eq!(exit_code(host.line(&open.to_string())), None);
        std::fs::remove_file(&path).unwrap();
        // As if the source had a picture: a JPEG preview not attached to anything.
        host.preview_refused = None;
        host.preview = Some(preview(host.inputs.clone()));
        let written = lines.borrow().len();

        // JPEG on, then the stream: the stream stops the JPEG preview.
        assert_eq!(exit_code(host.line(r#"{"preview": {"fps": 10, "max_width": 1280, "max_height": 720}}"#)), None);
        assert!(host.jpeg_preview_on && !host.stream_preview_on);
        assert_eq!(exit_code(host.line(STREAM)), None);
        assert!(host.stream_preview_on && !host.jpeg_preview_on);
        assert_eq!(lines.borrow().len(), written, "no error: {:?}", lines.borrow().last());

        // The tap takes up to PREVIEW_FRAMES_IN_FLIGHT not yet written, then refuses.
        let (frames, taken) = mpsc::channel();
        let mut tap = stream_preview_tap(frames, host.preview_in_flight.clone(), host.stream_generation);
        let frame = |key, byte| PreviewFrame { codec: VideoCodec::H264, key, t_ms: 12.5, data: vec![0, 0, 0, 1, byte] };
        for n in 0..PREVIEW_FRAMES_IN_FLIGHT {
            assert!(tap(frame(n == 0, 0x65)), "frame {n}");
        }
        assert!(!tap(frame(false, 0x41)));
        let Ok(Input::PreviewFrame(generation, first)) = taken.recv() else { panic!("no frame") };
        assert_eq!(exit_code(host.preview_frame(generation, first)), None);
        assert!(tap(frame(false, 0x41)));
        let line = lines.borrow().last().unwrap().clone();
        assert_eq!(line, json!({"preview_frame": {"codec": "h264", "key": true, "t_ms": 12.5, "data": "AAAAAWU="}}));

        // Off: frames still on their way are not written, and none is counted as waiting.
        assert_eq!(exit_code(host.line(STREAM_OFF)), None);
        assert!(!host.stream_preview_on);
        let before = lines.borrow().len();
        while let Ok(Input::PreviewFrame(generation, frame)) = taken.try_recv() {
            assert_eq!(exit_code(host.preview_frame(generation, frame)), None);
        }
        assert_eq!(lines.borrow().len(), before);
        assert_eq!(host.preview_in_flight.load(Ordering::Acquire), 0);

        // A JPEG stop also stops the stream preview.
        assert_eq!(exit_code(host.line(STREAM)), None);
        assert_eq!(exit_code(host.line(r#"{"preview": {"fps": 0, "max_width": 1280, "max_height": 720}}"#)), None);
        assert!(!host.stream_preview_on && !host.jpeg_preview_on);
        assert_eq!(lines.borrow().len(), before);

        // And a stream stop stops a running JPEG preview.
        assert_eq!(exit_code(host.line(r#"{"preview": {"fps": 10, "max_width": 1280, "max_height": 720}}"#)), None);
        assert!(host.jpeg_preview_on && !host.stream_preview_on);
        assert_eq!(exit_code(host.line(STREAM_OFF)), None);
        assert!(!host.stream_preview_on && !host.jpeg_preview_on);
        assert_eq!(lines.borrow().len(), before, "no error: {:?}", lines.borrow().last());
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    const STREAM_OFF: &str = r#"{"preview": {"fps": 0, "max_width": 1280, "max_height": 720, "mode": "stream"}}"#;

    #[test]
    fn a_stream_preview_frame_names_its_codec() {
        assert_eq!(preview_codec(VideoCodec::H264), "h264");
        assert_eq!(preview_codec(VideoCodec::H264High), "h264high");
        assert_eq!(preview_codec(VideoCodec::Av1), "av1");
    }

    #[test]
    fn a_frame_of_an_earlier_stream_preview_tap_is_not_written() {
        // Off then on again, and a frame the transport handed to the old tap arrives
        // after both lines were handled.
        let _serial = serial();
        let path = idr_file("generation");
        let (mut host, lines) = greeted(BOTH_FLAGS);
        let open = open_clear(&testdata_caps(), json!({ "file": { "path": path, "fps": 30 } }));
        assert_eq!(exit_code(host.line(&open.to_string())), None);
        std::fs::remove_file(&path).unwrap();
        host.preview_refused = None;
        host.preview = Some(preview(host.inputs.clone()));

        assert_eq!(exit_code(host.line(STREAM)), None);
        let (frames, taken) = mpsc::channel();
        let mut old = stream_preview_tap(frames.clone(), host.preview_in_flight.clone(), host.stream_generation);
        assert_eq!(exit_code(host.line(STREAM_OFF)), None);
        assert_eq!(exit_code(host.line(STREAM)), None);
        let mut new = stream_preview_tap(frames, host.preview_in_flight.clone(), host.stream_generation);
        let frame = |key, byte| PreviewFrame { codec: VideoCodec::H264, key, t_ms: 1.0, data: vec![0, 0, 0, 1, byte] };
        assert!(old(frame(false, 0x41)));
        assert!(new(frame(true, 0x65)));
        let written = lines.borrow().len();
        while let Ok(Input::PreviewFrame(generation, frame)) = taken.try_recv() {
            assert_eq!(exit_code(host.preview_frame(generation, frame)), None);
        }
        // Only the new tap's key frame.
        assert_eq!(lines.borrow().len(), written + 1);
        assert_eq!(lines.borrow().last().unwrap()["preview_frame"]["key"], true);
        assert_eq!(host.preview_in_flight.load(Ordering::Acquire), 0);
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    #[test]
    fn test_hook_refused_without_flag() {
        let _serial = serial();
        let (mut host, lines) = greeted(Flags { insecure_plain: true, test_hooks: false });
        assert_eq!(exit_code(host.line(r#"{"test_drop_media": {"count": 5}}"#)), None);
        let lines = lines.borrow();
        assert_eq!(lines[1]["error"]["fatal"], false);
        assert!(lines[1]["error"]["message"].as_str().unwrap().contains("--test-hooks"));
    }

    #[test]
    fn bad_open_is_fatal_and_bad_lines_are_not() {
        let _serial = serial();
        let (mut host, lines) = greeted(BOTH_FLAGS);
        assert_eq!(exit_code(host.line("not json")), None);
        assert_eq!(exit_code(host.line(r#"{"dance": {}}"#)), None);
        assert_eq!(exit_code(host.line(r#"{"start": {}}"#)), None);
        // Parameters the engine cannot use: an error, no panic.
        assert_eq!(exit_code(host.line(&open(e2ee(), json!({ "file": { "path": "/nonexistent.h264", "fps": 30 } })))), Some(1));
        let lines = lines.borrow();
        assert_eq!(lines[1]["error"]["fatal"], false);
        assert_eq!(lines[2]["error"]["message"], "unknown message dance");
        assert_eq!(lines[3]["error"]["message"], "start before opened");
        assert_eq!(lines[4]["error"]["fatal"], true);
        assert_eq!(lines[5]["closed"]["reason"], "error");
    }

    #[test]
    fn bad_key_length_is_fatal_at_open() {
        let _serial = serial();
        let (mut host, lines) = greeted(Flags::default());
        let mut bad = e2ee();
        bad["key"] = json!("AAECAwQFBgcICQoLDA0O");
        let path = idr_file("test");
        let next = host.line(&open(bad, json!({ "file": { "path": path, "fps": 30 } })));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exit_code(next), Some(1));
        assert!(lines.borrow()[1]["error"]["message"].as_str().unwrap().contains("15 bytes"));
    }

    /// Held by `logged` and by every test that runs the host's code.
    ///
    /// tracing caches a callsite's interest for all threads the first time any thread reaches
    /// it. While `logged`'s subscriber is the only one alive, a callsite first reached by a
    /// thread with no subscriber is cached as "never", and `logged` misses its event.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// What the host logs while `run` runs on this thread.
    fn logged(run: impl FnOnce()) -> String {
        let _serial = serial();
        #[derive(Clone, Default)]
        struct Buffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Buffer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_env_filter(tracing_subscriber::EnvFilter::new("trace"))
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn a_malformed_key_or_open_does_not_echo_the_key() {
        const SECRET: &str = "AAECAwQFBgcICQoLDA0ODw==";
        let mut replies = Vec::new();
        let log = logged(|| {
            // A malformed key after an open that failed, then a malformed open.
            let (mut host, lines) = greeted(Flags::default());
            host.open_tried = true;
            host.line(&format!(r#"{{"key": {{"format": "{SECRET}", "epoch": 1, "key": "{SECRET}"}}}}"#));
            host.line(&format!(r#"{{"key": {{"format": 1, "epoch": 1, "key": "{SECRET}"}}, "close": {{}}}}"#));
            replies.extend(lines.borrow().iter().cloned());

            let (mut host, lines) = greeted(Flags::default());
            let mut bad = e2ee();
            bad["kid"] = json!(SECRET);
            assert_eq!(exit_code(host.line(&open(bad, json!({ "file": { "path": "/x.h264", "fps": 30 } })))), Some(1));
            replies.extend(lines.borrow().iter().cloned());
        });
        // Hello and two errors for the keys, then hello, the open's fatal error and its close.
        assert_eq!(replies.len(), 6, "{replies:?}");
        assert_eq!(replies[4]["error"]["message"], "open: the fields do not fit the message");
        assert!(log.contains("the fields do not fit the message"), "{log}");
        let text = format!("{replies:?}");
        for (what, text) in [("replies", text.as_str()), ("log", log.as_str())] {
            assert!(!text.contains(SECRET) && !text.contains("AAECAw"), "{what}: {text}");
        }
    }

    #[test]
    fn watchdog_ends_after_its_time() {
        let (tx, rx) = mpsc::channel();
        let began = Instant::now();
        arm_watchdog(Duration::from_millis(50), 3, move |code| tx.send(code).unwrap());
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(3));
        assert!(began.elapsed() >= Duration::from_millis(50));
    }

    fn engine_events(inputs: &Receiver<Input>) -> Vec<Event> {
        inputs
            .try_iter()
            .map(|input| match input {
                Input::Engine(event) => event,
                _ => panic!("not an engine event"),
            })
            .collect()
    }

    #[test]
    fn engine_events_that_end_without_closed_close_as_an_error() {
        let (events, events_rx) = mpsc::channel();
        let (inputs, inputs_rx) = mpsc::channel();
        events.send(Event::Connected).unwrap();
        // The engine's thread is gone (a panic) without a last event.
        drop(events);
        forward_events(events_rx, inputs);
        let got = engine_events(&inputs_rx);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], Event::Connected);
        assert!(matches!(&got[1], Event::Error { fatal: true, .. }));
        assert_eq!(got[2], Event::Closed(CloseReason::Error));

        let (events, events_rx) = mpsc::channel();
        let (inputs, inputs_rx) = mpsc::channel();
        events.send(Event::Closed(CloseReason::Requested)).unwrap();
        drop(events);
        forward_events(events_rx, inputs);
        assert_eq!(engine_events(&inputs_rx), vec![Event::Closed(CloseReason::Requested)]);
    }

    #[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
    #[test]
    fn frame_channel_waits_for_hello_and_a_name_it_cannot_reach_is_an_error_the_process_survives() {
        let (mut host, lines) = make(Flags::default());
        let last = |lines: &Lines| lines.borrow().last().cloned().unwrap();
        assert_eq!(exit_code(host.line(r#"{"frame_channel": {"name": "pylon-frames-x"}}"#)), None);
        assert_eq!(last(&lines)["error"]["message"], "hello must come first");
        host.line(HELLO);
        let secret = json!({"name": "pylon-frames-x", "secret": "0123456789abcdef0123456789abcdef"});
        if !frames::PICTURES_HANDED_OUT {
            // Where no picture is handed out, every frame_channel is refused with one text.
            for body in [json!({"name": "pylon-frames-x"}), secret] {
                assert_eq!(exit_code(host.line(&json!({ "frame_channel": body }).to_string())), None);
                assert_eq!(last(&lines)["error"], json!({"message": frames::NOT_HERE, "fatal": false, "t_ms": last(&lines)["error"]["t_ms"]}));
            }
        } else {
            // A secret is the other system's: here a body other than one name.
            for body in [json!({}), json!({"name": 3}), json!({"name": "a", "other": 1}), secret] {
                assert_eq!(exit_code(host.line(&json!({ "frame_channel": body }).to_string())), None);
                assert_eq!(last(&lines)["error"]["message"], frames::BODY_REFUSAL);
            }
            assert_eq!(frames::BODY_REFUSAL, "frame_channel: the body is {\"name\": <the host's socket name>}");
            assert_eq!(exit_code(host.line(r#"{"frame_channel": {"name": "with space"}}"#)), None);
            assert_eq!(last(&lines)["error"]["message"], "frame_channel: not a frame channel name");
            assert_eq!(exit_code(host.line(r#"{"frame_channel": {"name": "pylon-frames-nobody-listens-here"}}"#)), None);
            let error = last(&lines);
            assert!(error["error"]["message"].as_str().unwrap().starts_with("frame_channel: "), "{error}");
            assert_eq!(error["error"]["fatal"], false);
        }
        // The test sources stay behind the test hooks.
        assert_eq!(exit_code(host.line(r#"{"test_video_source_stats": {}}"#)), None);
        assert_eq!(last(&lines)["error"]["message"], "test_video_source_stats is refused without --test-hooks");
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
    }

    #[cfg(all(feature = "video", target_os = "linux"))]
    #[test]
    fn the_test_video_source_stats_answer_carries_t_ms_as_every_message_of_the_sidecar_does() {
        let (mut host, lines) = greeted(BOTH_FLAGS);
        assert_eq!(exit_code(host.line(r#"{"test_video_source_stats": {}}"#)), None);
        let answer = lines.borrow().last().cloned().unwrap();
        assert!(answer["test_video_source_stats"]["t_ms"].is_number(), "{answer}");
    }

    #[test]
    fn close_and_end_of_input_exit_0() {
        let _serial = serial();
        let (mut host, lines) = greeted(Flags::default());
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
        assert_eq!(lines.borrow()[1]["closed"]["reason"], "close");

        let (mut host, lines) = make(Flags::default());
        assert_eq!(exit_code(host.line(r#"{"close": {}}"#)), Some(0));
        assert_eq!(lines.borrow()[0]["closed"]["reason"], "close");

        let (mut host, lines) = make(Flags::default());
        assert_eq!(exit_code(host.end_of_input()), Some(0));
        assert_eq!(lines.borrow()[0]["closed"]["reason"], "end_of_input");
    }
}
