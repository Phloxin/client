// The share's captures, sources and engines as they are on this machine: what the share's state
// machine asks for by number is made, held and ended here.
//
// Who holds what:
// - `LiveShareMedia`, on the call's task, holds each capture, each source no engine was given yet
//   and each engine, under the number the machine gave it. Without it all of them end.
// - The thread that builds a source shares the capture until it is built, and puts the source where
//   the call's task finds it (`Sources`). Let go of meanwhile, the source ends on that thread and
//   nobody hears of it.
// - A source given to an engine is the engine's: it runs, and closes its encoder, on the source's
//   thread there. A source that never ran closes its encoder on a thread of its own, wherever it is
//   let go of (`Unrun`).
//
// Which thread ends which, since the call's task waits for none of it:
// - A capture is told to stop at once. Its own thread is waited for on another.
// - An engine is closed on a thread made for that, which waits for the engine's threads. The thread
//   that hands on the engine's events ends with the engine's channel.
// - None of these threads is waited for by anybody. One that never comes back, over a source stuck
//   in a driver, keeps what it holds until the process ends, and holds up neither the leave nor the
//   end of the process: they are plain threads, not the runtime's blocking ones, which a runtime
//   waits for when it ends.
//
// News goes to one channel. That of a capture and of an engine passes through a `Line`, that of a
// source is sent only while its place in `Sources` is there: once the machine has let go of the
// number, nothing more is sent under it, but for the `EngineClosed` it waits for.

use std::{
    collections::HashMap,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc},
    thread,
    time::Instant,
};

use pylon_media::{
    AudioParams, Degrade, Engine, Error, Event, FrameSink, ICE_RESTART_LIMIT, Layers, OpenParams,
    Opened, PreviewTap, Source, SourceControl, VideoCodec,
    audio::{AudioSource, CapturedAudioSource, ToneAudioSource},
    open_in_call,
    video::{
        self, EncoderChoice, PatternKind, Preview,
        capture::{CaptureEvent, ScreenCapture},
        software,
    },
};
use pylon_voice_e2ee::SendingKey;
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, warn};

use super::{
    plan::{self, CaptureTarget, SoundMode},
    source::{
        CaptureId, CaptureNews, CaptureSpec, SenderId, ShareInput, ShareMedia, SourceId, SourcePlan,
    },
};

/// Tells what a capture has to say, from the capture's thread.
pub(super) type News = Box<dyn Fn(CaptureNews) + Send + Sync>;

/// What captures, encodes and sounds here, apart from the rest so that a test can hold any of it
/// up or let it fail.
pub(super) trait System: Send + Sync + 'static {
    /// May take long: a driver is opened for it.
    fn codecs(&self, choice: EncoderChoice) -> Vec<VideoCodec>;
    /// Does not wait. An error when the capture cannot even start.
    fn capture(&self, spec: &CaptureSpec, news: News) -> Result<Arc<dyn Capture>, String>;
    /// Does not wait: what it captures is opened once it runs.
    fn sound(&self, sound: &SoundMode) -> Box<dyn AudioSource>;
}

/// A capture that runs or is being chosen. Dropping it waits for its thread.
pub(super) trait Capture: Send + Sync {
    /// Has it end, without waiting for that.
    fn stop(&self);
    /// Another source over it, beside those that run. May take long.
    fn source(&self, plan: &SourcePlan) -> Result<Box<dyn Source>, String>;
}

fn text<T>(result: Result<T, Error>) -> Result<T, String> {
    result.map_err(|error| error.to_string())
}

/// This machine.
struct Machine {
    /// Where the seconds of the test tone and of the test pattern's flash begin, for both the
    /// same: what a viewer sees between them is what the sound is off by.
    epoch: Instant,
}

/// This machine, with an epoch that begins now.
pub(super) fn this_machine() -> Arc<dyn System> {
    Arc::new(Machine {
        epoch: Instant::now(),
    })
}

impl System for Machine {
    fn codecs(&self, choice: EncoderChoice) -> Vec<VideoCodec> {
        video::share_codecs(choice)
    }

    fn capture(&self, spec: &CaptureSpec, news: News) -> Result<Arc<dyn Capture>, String> {
        if let CaptureTarget::Pattern {
            width,
            height,
            fps,
            stress,
        } = spec.target
        {
            news(CaptureNews::Ready {
                width,
                height,
                restore_token: None,
            });
            return Ok(Arc::new(Pattern {
                width,
                height,
                fps,
                stress,
                epoch: self.epoch,
            }));
        }
        Ok(Arc::new(open_screen(spec, news)?))
    }

    fn sound(&self, sound: &SoundMode) -> Box<dyn AudioSource> {
        match sound {
            SoundMode::Tone => Box::new(ToneAudioSource::new(self.epoch)),
            SoundMode::Captured(mode) => Box::new(CapturedAudioSource::new(mode.clone())),
        }
    }
}

/// The desktop's dialog, whose choice the compositor hands out as GPU buffers, or in memory for a
/// share encoded on the CPU.
#[cfg(target_os = "linux")]
fn open_screen(spec: &CaptureSpec, news: News) -> Result<ScreenCapture, String> {
    if spec.target != CaptureTarget::Desktop {
        return Err("only the desktop's own dialog can choose what is shared here".into());
    }
    let token = spec.restore_token.clone();
    let events = move |event: CaptureEvent| news(event.into());
    text(match spec.choice {
        EncoderChoice::Hardware => ScreenCapture::start(token, Some(spec.max_fps), events),
        EncoderChoice::Software => {
            ScreenCapture::start_in_memory(token, Some(spec.max_fps), events)
        }
    })
}

/// The screen or the window named.
#[cfg(target_os = "windows")]
fn open_screen(spec: &CaptureSpec, news: News) -> Result<ScreenCapture, String> {
    use pylon_media::video::capture::CaptureTarget as Named;
    let target = match &spec.target {
        CaptureTarget::Screen { x, y } => Named::Monitor { x: *x, y: *y },
        CaptureTarget::Window { handle, .. } => Named::Window(*handle),
        CaptureTarget::Desktop | CaptureTarget::Pattern { .. } => {
            return Err("this system has no dialog to choose with".into());
        }
    };
    let events = move |event: CaptureEvent| news(event.into());
    text(ScreenCapture::start_on_any_adapter(
        Some(target),
        Some(spec.max_fps),
        events,
    ))
}

impl Capture for ScreenCapture {
    fn stop(&self) {
        ScreenCapture::stop(self);
    }

    fn source(&self, plan: &SourcePlan) -> Result<Box<dyn Source>, String> {
        text(video::share_source(
            self,
            plan.fps,
            plan.max_width,
            plan.max_height,
            plan.max_bitrate,
            plan.codec,
            plan.choice,
        ))
    }
}

/// The test pattern, which nothing captures: each source draws its own.
struct Pattern {
    width: u32,
    height: u32,
    fps: u32,
    stress: bool,
    epoch: Instant,
}

impl Pattern {
    /// The size and the rate it is drawn at for `plan`: a pattern's source encodes what it draws,
    /// so what a capture's picture is scaled down to is drawn in that size.
    fn drawn(&self, plan: &SourcePlan) -> (u32, u32, u32) {
        let max = (plan.max_width, plan.max_height);
        let (width, height) = plan::fitted_size((self.width, self.height), max);
        (width, height, self.fps.min(plan.fps))
    }
}

impl Capture for Pattern {
    fn stop(&self) {}

    fn source(&self, plan: &SourcePlan) -> Result<Box<dyn Source>, String> {
        let (width, height, fps) = self.drawn(plan);
        let kind = if self.stress {
            PatternKind::Stress
        } else {
            PatternKind::Screen
        };
        let source = match plan.choice {
            EncoderChoice::Hardware => video::pattern_source,
            EncoderChoice::Software => software::pattern_source,
        };
        text(source(
            width,
            height,
            fps,
            false,
            kind,
            plan.max_bitrate,
            plan.codec,
            Some(self.epoch),
        ))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The threads that do what takes time.
#[derive(Clone, Default)]
struct Work(Arc<()>);

impl Work {
    /// Does `work` on a thread of its own. Without one, `work` and what it holds are dropped here.
    fn begin(&self, name: &str, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let held = self.clone();
        thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                work();
                drop(held);
            })
            .map(drop)
    }
}

/// Where the news of one capture or engine goes, until the machine lets go of it.
#[derive(Clone)]
pub(super) struct Line(Arc<Mutex<Option<UnboundedSender<ShareInput>>>>);

impl Line {
    pub(super) fn new(out: &UnboundedSender<ShareInput>) -> Self {
        Self(Arc::new(Mutex::new(Some(out.clone()))))
    }

    fn send(&self, input: ShareInput) {
        if let Some(out) = &*lock(&self.0) {
            // With nobody left to read it, nobody needs it.
            let _ = out.send(input);
        }
    }

    /// Nothing is sent any more once this returns.
    fn cut(&self) {
        *lock(&self.0) = None;
    }
}

/// A source no engine has run. Closing its encoder can take as long as a driver likes, so whoever
/// lets go of it, an engine that has stopped too, does not do that itself.
struct Unrun {
    source: Option<Box<dyn Source>>,
    work: Work,
}

// Every method of the trait is passed on: one left out would answer what the trait does by itself.
impl Source for Unrun {
    fn run(&mut self, sink: FrameSink, control: &SourceControl) {
        if let Some(mut source) = self.source.take() {
            source.run(sink, control);
        }
    }

    fn attach_preview(&mut self, preview: Arc<Preview>) -> bool {
        self.source
            .as_mut()
            .is_some_and(|source| source.attach_preview(preview))
    }

    fn set_degrade(&mut self, degrade: Degrade) {
        if let Some(source) = &mut self.source {
            source.set_degrade(degrade);
        }
    }
}

impl Drop for Unrun {
    fn drop(&mut self) {
        if let Some(source) = self.source.take()
            && let Err(error) = self.work.begin("pylon-share drop", move || {
                drop(source);
                pylon_media::memory::reclaim_unused_heap();
            })
        {
            warn!(%error, "no thread to close a source on: it was waited for");
        }
    }
}

/// The sources asked for that no engine was given yet, `None` while one is built. One that is not
/// here when it is built was let go of.
type Sources = HashMap<SourceId, Option<Unrun>>;

struct Captured {
    capture: Arc<dyn Capture>,
    line: Line,
}

struct Sending {
    engine: Engine,
    line: Line,
}

/// What this machine encodes, once it is known.
#[derive(Default)]
struct Codecs {
    hardware: OnceLock<Vec<VideoCodec>>,
    software: OnceLock<Vec<VideoCodec>>,
}

/// The real `ShareMedia`. Its news come out of the channel `new` returns, to be handed to
/// `Share::input` in their order.
pub struct LiveShareMedia {
    system: Arc<dyn System>,
    out: UnboundedSender<ShareInput>,
    codecs: Arc<Codecs>,
    captures: HashMap<CaptureId, Captured>,
    sources: Arc<Mutex<Sources>>,
    engines: HashMap<SenderId, Sending>,
    work: Work,
}

impl LiveShareMedia {
    /// Asks at once, on a thread, what this machine encodes: to be made well before the first share
    /// can be asked for.
    pub fn new() -> (Self, UnboundedReceiver<ShareInput>) {
        Self::with(this_machine())
    }

    pub(super) fn with(system: Arc<dyn System>) -> (Self, UnboundedReceiver<ShareInput>) {
        let (out, news) = unbounded_channel();
        let media = Self {
            system: system.clone(),
            out,
            codecs: Arc::default(),
            captures: HashMap::new(),
            sources: Arc::default(),
            engines: HashMap::new(),
            work: Work::default(),
        };
        let codecs = media.codecs.clone();
        let asked = media.work.begin("pylon-share codecs", move || {
            // The one that asks no driver first.
            let _ = codecs.software.set(system.codecs(EncoderChoice::Software));
            let _ = codecs.hardware.set(system.codecs(EncoderChoice::Hardware));
        });
        if let Err(error) = asked {
            warn!(%error, "what the GPU encodes is not known: shares are encoded on the CPU");
        }
        (media, news)
    }

    /// `Engine::set_stream_preview` on the engine `id`.
    pub fn set_preview_tap(&self, id: SenderId, tap: Option<PreviewTap>) -> Result<(), String> {
        text(self.engine(id)?.set_stream_preview(tap))
    }

    /// Whether nothing is held or being done any more: no capture, no engine, no source that no
    /// engine was given, and no thread that makes, watches or ends one.
    pub fn is_at_rest(&self) -> bool {
        self.captures.is_empty()
            && self.engines.is_empty()
            && lock(&self.sources).is_empty()
            && Arc::strong_count(&self.work.0) == 1
    }

    fn engine(&self, id: SenderId) -> Result<&Engine, String> {
        let sending = self.engines.get(&id);
        sending
            .map(|sending| &sending.engine)
            .ok_or_else(|| "there is no such engine".into())
    }

    fn engine_mut(&mut self, id: SenderId) -> Result<&mut Engine, String> {
        let sending = self.engines.get_mut(&id);
        sending
            .map(|sending| &mut sending.engine)
            .ok_or_else(|| "there is no such engine".into())
    }

    fn tell(&self, input: ShareInput) {
        let _ = self.out.send(input);
    }

    /// The source `id`, for an engine.
    fn take(&self, id: SourceId) -> Result<Box<dyn Source>, String> {
        match lock(&self.sources).remove(&id) {
            Some(Some(source)) => Ok(Box::new(source)),
            Some(None) => Err("the source is not built yet".into()),
            None => Err("there is no such source".into()),
        }
    }
}

/// Builds a source over `capture`. A panic in it is an error, or it would be waited for for ever.
fn build(capture: &dyn Capture, plan: &SourcePlan) -> Result<Box<dyn Source>, String> {
    let built = catch_unwind(AssertUnwindSafe(|| {
        let mut source = capture.source(plan)?;
        source.set_degrade(plan.degrade);
        Ok(source)
    }));
    built.unwrap_or_else(|_| Err("building the source panicked".into()))
}

/// Hands on an engine's events until its last one. A channel that ends before that is an engine
/// that panicked.
pub(super) fn hand_on(id: SenderId, events: mpsc::Receiver<Event>, line: &Line) {
    for event in events {
        let last = matches!(event, Event::Closed(_));
        line.send(ShareInput::Engine(id, Box::new(event)));
        if last {
            return;
        }
    }
    line.send(ShareInput::EngineLost(id));
}

impl ShareMedia for LiveShareMedia {
    // Before the answers are there the GPU counts as encoding nothing. Then a share begins on the
    // CPU, which works on every machine and asks no driver; were the GPU promised, a share could
    // wait without end for a source from a driver that is stuck on this very question. The CPU's
    // two are those of every build of ours; one without them says so when the source is built.
    fn codecs(&self, choice: EncoderChoice) -> Vec<VideoCodec> {
        match choice {
            EncoderChoice::Hardware => self.codecs.hardware.get().cloned().unwrap_or_default(),
            EncoderChoice::Software => match self.codecs.software.get() {
                Some(codecs) => codecs.clone(),
                None => vec![VideoCodec::H264High, VideoCodec::H264],
            },
        }
    }

    fn open_capture(&mut self, id: CaptureId, spec: &CaptureSpec) -> Result<(), String> {
        debug!(
            target = ?spec.target,
            encoder = ?spec.choice,
            asks = spec.restore_token.is_none(),
            "a capture for a share"
        );
        let line = Line::new(&self.out);
        let news = line.clone();
        let news = Box::new(move |told| news.send(ShareInput::Capture(id, told)));
        let capture = self.system.capture(spec, news)?;
        self.captures.insert(id, Captured { capture, line });
        Ok(())
    }

    fn drop_capture(&mut self, id: CaptureId) {
        let Some(Captured { capture, line }) = self.captures.remove(&id) else {
            return;
        };
        line.cut();
        capture.stop();
        let ending = self.work.begin("pylon-share drop", move || {
            drop(capture);
            pylon_media::memory::reclaim_unused_heap();
        });
        if let Err(error) = ending {
            warn!(%error, "no thread to end a capture on: it was waited for");
        }
    }

    fn build_source(&mut self, id: SourceId, plan: &SourcePlan) {
        let Some(captured) = self.captures.get(&plan.capture) else {
            let gone = "what was to be shared is not captured any more";
            self.tell(ShareInput::Source(id, Err(gone.into())));
            return;
        };
        let (capture, plan) = (captured.capture.clone(), plan.clone());
        lock(&self.sources).insert(id, None);
        let sources = self.sources.clone();
        let (out, work) = (self.out.clone(), self.work.clone());
        let building = self.work.begin("pylon-share build", move || {
            let built = build(&*capture, &plan);
            drop(capture);
            let mut sources = lock(&sources);
            let Some(place) = sources.get_mut(&id) else {
                drop(sources);
                debug!("a source nobody waits for any more was built");
                drop(built);
                return;
            };
            let answer = match built {
                Ok(source) => {
                    let source = Some(source);
                    *place = Some(Unrun { source, work });
                    Ok(())
                }
                Err(reason) => {
                    sources.remove(&id);
                    Err(reason)
                }
            };
            // Under the lock: once it is let go of, nothing is told of it any more.
            let _ = out.send(ShareInput::Source(id, answer));
        });
        if let Err(error) = building {
            lock(&self.sources).remove(&id);
            let reason = format!("no thread to build a source on: {error}");
            self.tell(ShareInput::Source(id, Err(reason)));
        }
    }

    fn drop_source(&mut self, id: SourceId) {
        lock(&self.sources).remove(&id);
    }

    fn open_engine(&mut self, id: SenderId, params: OpenParams) -> Result<Opened, String> {
        let (engine, opened, events) = text(open_in_call(params, Layers::One))?;
        let line = Line::new(&self.out);
        let news = line.clone();
        self.work
            .begin("pylon-share events", move || hand_on(id, events, &news))
            .map_err(|error| format!("no thread for its events: {error}"))?;
        self.engines.insert(id, Sending { engine, line });
        Ok(opened)
    }

    fn start(&mut self, id: SenderId, source: SourceId) -> Result<(), String> {
        let source = self.take(source)?;
        text(self.engine_mut(id)?.start(source))
    }

    fn replace_source(&mut self, id: SenderId, source: SourceId) -> Result<(), String> {
        let source = self.take(source)?;
        text(self.engine(id)?.replace_source(source))
    }

    fn set_codec(&mut self, id: SenderId, codec: VideoCodec) -> Result<Value, String> {
        text(self.engine(id)?.set_codec(codec))
    }

    fn start_stream(&mut self, id: SenderId) -> Result<(), String> {
        text(self.engine(id)?.start_stream())
    }

    fn set_key(&mut self, id: SenderId, key: &SendingKey) -> Result<(), String> {
        text(self.engine(id)?.set_key(key.format, key.epoch, key.key))
    }

    fn set_cap(
        &mut self,
        id: SenderId,
        bps: u64,
        limit_bps: u64,
        alone: bool,
    ) -> Result<(), String> {
        text(self.engine(id)?.set_share_cap(bps, limit_bps, alone))
    }

    fn set_paused(&mut self, id: SenderId, paused: bool) -> Result<(), String> {
        text(self.engine(id)?.set_paused(paused))
    }

    fn request_key_frame(&mut self, id: SenderId) -> Result<(), String> {
        text(self.engine(id)?.request_key_frame())
    }

    fn restart_ice(&mut self, id: SenderId, ice_parameters: &Value) -> Result<(), String> {
        let engine = self.engine(id)?;
        text(engine.restart_ice(ice_parameters, ICE_RESTART_LIMIT))
    }

    fn add_audio(&mut self, id: SenderId, params: AudioParams) -> Result<Value, String> {
        text(self.engine(id)?.add_audio(params))
    }

    fn start_audio(&mut self, id: SenderId, sound: &SoundMode) -> Result<(), String> {
        let source = self.system.sound(sound);
        text(self.engine_mut(id)?.start_audio(source))
    }

    fn end_audio(&mut self, id: SenderId) -> Result<(), String> {
        text(self.engine(id)?.end_audio())
    }

    fn close_engine(&mut self, id: SenderId) {
        let Some(Sending { mut engine, line }) = self.engines.remove(&id) else {
            return;
        };
        line.cut();
        let out = self.out.clone();
        let closing = self.work.begin("pylon-share close", move || {
            engine.close();
            drop(engine);
            pylon_media::memory::reclaim_unused_heap();
            let _ = out.send(ShareInput::EngineClosed(id));
        });
        if let Err(error) = closing {
            warn!(%error, "no thread to close an engine on: it was waited for");
            self.tell(ShareInput::EngineClosed(id));
        }
    }
}

impl Drop for LiveShareMedia {
    fn drop(&mut self) {
        for id in self.engines.keys().copied().collect::<Vec<_>>() {
            self.close_engine(id);
        }
        for id in self.captures.keys().copied().collect::<Vec<_>>() {
            self.drop_capture(id);
        }
        lock(&self.sources).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_is_drawn_within_the_sources_size_and_rate_and_never_larger_than_itself() {
        let pattern = Pattern {
            width: 1920,
            height: 1080,
            fps: 30,
            stress: false,
            epoch: Instant::now(),
        };
        for ((max_width, max_height, fps), drawn) in [
            ((1280, 720, 60), (1280, 720, 30)),
            ((3840, 2160, 60), (1920, 1080, 30)),
            ((1920, 1080, 15), (1920, 1080, 15)),
        ] {
            let plan = SourcePlan {
                capture: CaptureId(1),
                fps,
                max_width,
                max_height,
                max_bitrate: 2_000_000,
                codec: VideoCodec::H264,
                choice: EncoderChoice::Software,
                degrade: Degrade::Size,
            };
            assert_eq!(pattern.drawn(&plan), drawn);
        }
    }
}
