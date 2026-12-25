//! The helper as a whole: when it runs, how it is, and who hears of its end.
//!
//! One thread watches over it (`supervise`). It alone starts the helper, as on Linux the system ends
//! the helper with the thread that started it. Each run of the helper has two threads more, one that
//! reads what it says and one that writes to it.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pylon_web_ipc::{
    Packet, Receiver, Refusal, SHELL_ORIGIN, SandboxReport, Sender, SharedMemory, SurfaceId,
    ToHelper, ToHost, messages::PROTOCOL,
};

use crate::{
    os,
    pump::Pump,
    surface::{OpenError, Shared, Surface, SurfaceEvent, SurfaceSpec},
};

/// How long the helper may take to be ready.
const TO_START: Duration = Duration::from_secs(30);
/// How long it may take to end when it was asked to.
const TO_END: Duration = Duration::from_secs(2);
/// The same when the client itself ends.
const TO_END_NOW: Duration = Duration::from_millis(500);
/// The most that waits to be written to it. A helper that lets this much pile up takes nothing.
const MOST_QUEUED: usize = 96 * 1024 * 1024;
/// The longest external URL the client will forward.
const LONGEST_EXTERNAL_URL: usize = 8 * 1024;

fn is_allowed_external_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() <= LONGEST_EXTERNAL_URL
        && !url.starts_with(SHELL_ORIGIN)
        && !url.bytes().any(|b| b.is_ascii_control())
}

pub struct HostConfig {
    /// The helper's program. The browser engine's files are beside it.
    pub helper: PathBuf,
    /// How long the helper stays without a page.
    pub idle: Duration,
    /// The user's language (`en-US`): that of the engine's own words, and what pages are told.
    pub language: String,
    /// Set for the helper beside what this process has.
    pub env: Vec<(OsString, OsString)>,
    /// Where the helper's output goes. None for nowhere.
    pub log: Option<PathBuf>,
}

impl HostConfig {
    pub fn new(helper: PathBuf) -> Self {
        Self {
            helper,
            idle: Duration::from_secs(60),
            language: "en-US".to_owned(),
            env: Vec::new(),
            log: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperState {
    /// It is not needed: before the first page, and some time after the last.
    NotStarted,
    Starting,
    Running,
    /// It ended by itself. The next page starts it again.
    Stopped(Stopped),
    /// It cannot run here. The next page tries again.
    CannotStart(CannotStart),
}

/// Why a page has gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stopped {
    /// The page's own process ended; the helper goes on.
    PageCrashed(String),
    /// The helper ended: with this code, or by a signal. No code either if it was slow to go.
    Exited {
        code: Option<i32>,
    },
    /// The helper took nothing any more, and was ended.
    NotResponding,
    CannotStart(CannotStart),
    /// The `WebHost` is gone.
    HostEnded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CannotStart {
    /// The system does not let programs make user namespaces, which the browser engine's sandbox is
    /// made of. Pages are not shown without it.
    NoUserNamespaces,
    /// There is no Wayland display.
    NoWayland,
    /// The processes that run pages were not confined, or could not have been.
    SandboxOff,
    /// The program is not there, or the system does not start it.
    NoProgram(String),
    /// The program is not the one that belongs to this client.
    WrongVersion,
    /// The browser engine did not start.
    Engine { code: i32 },
}

impl From<Refusal> for CannotStart {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::NoUserNamespaces => Self::NoUserNamespaces,
            Refusal::NoWayland => Self::NoWayland,
            Refusal::SandboxOff => Self::SandboxOff,
            Refusal::Engine { code } => Self::Engine { code },
        }
    }
}

impl fmt::Display for CannotStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoUserNamespaces => f.write_str("user namespaces are not allowed on this system"),
            Self::NoWayland => f.write_str("there is no Wayland display"),
            Self::SandboxOff => f.write_str("the browser engine's sandbox is not on"),
            Self::NoProgram(why) => write!(f, "the web helper does not start: {why}"),
            Self::WrongVersion => f.write_str("the web helper is of another version"),
            Self::Engine { code } => write!(f, "the browser engine did not start ({code})"),
        }
    }
}

impl std::error::Error for CannotStart {}

/// Something for the helper.
pub(crate) struct Outgoing {
    pub message: ToHelper,
    pub bytes: Vec<u8>,
    pub memory: Option<Arc<SharedMemory>>,
}

type OnState = Box<dyn Fn(HelperState) + Send + Sync>;

pub(crate) struct Host {
    config: HostConfig,
    on_state: OnState,
    inner: Mutex<Inner>,
    /// For the thread that watches: something in `inner` is new.
    news: Condvar,
    pump: Pump,
}

struct Inner {
    state: HelperState,
    run: Option<Run>,
    runs: u64,
    opened: u64,
    /// The pages of the run there is.
    surfaces: BTreeMap<SurfaceId, Arc<Shared>>,
    /// When the helper was last wanted while no page was open.
    idle_since: Instant,
    ending: bool,
    sandbox: Option<SandboxReport>,
    pid: Option<u32>,
}

/// One life of the helper, from when it is wanted.
struct Run {
    number: u64,
    to_helper: mpsc::Sender<Outgoing>,
    /// The other end, until the helper is started.
    to_start: Option<mpsc::Receiver<Outgoing>>,
    queued: Arc<AtomicUsize>,
    since: Instant,
    ready: bool,
    /// A process that runs a page has been seen, and all of those are confined.
    confined: bool,
    ended: Option<Ended>,
}

#[derive(Debug, Clone)]
enum Ended {
    /// It closed the channel.
    Gone,
    NotResponding,
    CannotStart(CannotStart),
}

/// What the watching thread does next.
enum Step {
    Tell(HelperState),
    Start(u64, mpsc::Receiver<Outgoing>),
    /// The run is over.
    Clear(Ended, Vec<Arc<Shared>>),
    /// Nobody has needed it for long enough.
    Idle(mpsc::Sender<Outgoing>),
    End(Option<mpsc::Sender<Outgoing>>, Vec<Arc<Shared>>),
}

impl Host {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    /// Sees to it that there is a run, and gives it.
    fn wanted<'a>(&self, inner: &'a mut Inner) -> &'a mut Run {
        if inner.run.is_none() {
            let (to_helper, to_start) = mpsc::channel();
            inner.runs += 1;
            inner.state = HelperState::Starting;
            inner.sandbox = None;
            inner.run = Some(Run {
                number: inner.runs,
                to_helper,
                to_start: Some(to_start),
                queued: Arc::default(),
                since: Instant::now(),
                ready: false,
                confined: false,
                ended: None,
            });
            self.news.notify_one();
        }
        inner.run.as_mut().expect("made above")
    }

    fn warm_up(&self) {
        let mut inner = self.lock();
        if !inner.ending {
            inner.idle_since = Instant::now();
            self.wanted(&mut inner);
        }
    }

    pub fn opened(&self, surface: &Arc<Shared>, messages: Vec<Outgoing>) {
        self.pump.add(Arc::downgrade(surface));
        let mut inner = self.lock();
        if inner.ending {
            drop(inner);
            return surface.stop(Stopped::HostEnded);
        }
        // One that is over but not cleared away yet takes its pages with it, so this one waits for
        // the next.
        if inner.run.as_ref().is_some_and(|run| run.ended.is_some()) {
            let clear = Self::clear(&mut inner);
            self.wanted(&mut inner);
            inner.surfaces.insert(surface.id, Arc::clone(surface));
            for message in messages {
                Self::send_in(&inner, message);
            }
            drop(inner);
            if let Some((ended, surfaces)) = clear {
                stop_all(&surfaces, &ended.stopped(None));
            }
            return;
        }
        self.wanted(&mut inner);
        inner.surfaces.insert(surface.id, Arc::clone(surface));
        for message in messages {
            Self::send_in(&inner, message);
        }
    }

    pub fn closed(&self, surface: SurfaceId) {
        let mut inner = self.lock();
        if inner.surfaces.remove(&surface).is_some() && inner.surfaces.is_empty() {
            inner.idle_since = Instant::now();
            self.news.notify_one();
        }
    }

    pub fn send(&self, message: Outgoing) {
        if Self::send_in(&self.lock(), message) {
            self.news.notify_one();
        }
    }

    /// Whether too much waits now.
    fn send_in(inner: &Inner, message: Outgoing) -> bool {
        let Some(run) = &inner.run else {
            return false;
        };
        let len = message.bytes.len() + size_of::<Outgoing>();
        let queued = run.queued.fetch_add(len, Ordering::Relaxed) + len;
        // The other end goes only with the run.
        let _ = run.to_helper.send(message);
        queued > MOST_QUEUED
    }

    /// Takes a run that is over out, with its pages.
    fn clear(inner: &mut Inner) -> Option<(Ended, Vec<Arc<Shared>>)> {
        let ended = inner.run.as_ref()?.ended.clone()?;
        inner.run = None;
        let surfaces = std::mem::take(&mut inner.surfaces);
        Some((ended, surfaces.into_values().collect()))
    }

    /// The run is over, unless there is another by now.
    fn ended(&self, number: u64, ended: Ended) {
        let mut inner = self.lock();
        if let Some(run) = inner.run.as_mut().filter(|run| run.number == number)
            && run.ended.is_none()
        {
            run.ended = Some(ended);
            self.news.notify_one();
        }
    }

    /// Waits for something to do.
    fn next_step(&self, told: &HelperState) -> Step {
        let mut inner = self.lock();
        loop {
            if inner.ending {
                let surfaces = std::mem::take(&mut inner.surfaces);
                let run = inner.run.take();
                let to_helper = run.map(|run| run.to_helper);
                return Step::End(to_helper, surfaces.into_values().collect());
            }
            if let Some((ended, surfaces)) = Self::clear(&mut inner) {
                return Step::Clear(ended, surfaces);
            }
            if inner.state != *told {
                return Step::Tell(inner.state.clone());
            }
            let now = Instant::now();
            let idle_at = inner.idle_since + self.config.idle;
            let empty = inner.surfaces.is_empty();
            let mut wake_at = None;
            if let Some(run) = &mut inner.run {
                if let Some(messages) = run.to_start.take() {
                    run.since = now;
                    return Step::Start(run.number, messages);
                }
                let late = !run.ready && now >= run.since + TO_START;
                if late || run.queued.load(Ordering::Relaxed) > MOST_QUEUED {
                    run.ended = Some(Ended::NotResponding);
                    continue;
                }
                if !run.ready {
                    wake_at = Some(run.since + TO_START);
                } else if empty {
                    if now >= idle_at {
                        let run = inner.run.take().expect("there is one");
                        inner.state = HelperState::NotStarted;
                        return Step::Idle(run.to_helper);
                    }
                    wake_at = Some(idle_at);
                }
            }
            inner = match wake_at {
                Some(at) => {
                    let wait = at.saturating_duration_since(now);
                    self.news.wait_timeout(inner, wait).unwrap().0
                }
                None => self.news.wait(inner).unwrap(),
            };
        }
    }

    fn supervise(self: Arc<Self>) {
        let mut told = HelperState::NotStarted;
        let mut child: Option<os::Child> = None;
        // Holds the OS channel sender until `ToHost::Ready` hands it to the writer thread, so
        // shutdown while `Starting` can still write `ToHelper::Shutdown` and close the pipe.
        let mut pending_sender: Option<Arc<Mutex<Option<Sender>>>> = None;
        loop {
            match self.next_step(&told) {
                Step::Tell(state) => {
                    (self.on_state)(state.clone());
                    told = state;
                }
                Step::Start(number, messages) => {
                    // The one before it has gone, or goes now.
                    close_pending(pending_sender.take(), false);
                    end(child.take(), Duration::ZERO);
                    match os::start(&self.config) {
                        Ok((started, sender, receiver)) => {
                            self.lock().pid = Some(started.id());
                            child = Some(started);
                            let pending = Arc::new(Mutex::new(Some(sender)));
                            pending_sender = Some(Arc::clone(&pending));
                            let host = Arc::clone(&self);
                            spawn("web helper in", move || {
                                host.listen(number, receiver, pending, messages);
                            });
                        }
                        Err(error) => {
                            let why = CannotStart::NoProgram(error.to_string());
                            self.ended(number, Ended::CannotStart(why));
                        }
                    }
                }
                Step::Clear(ended, surfaces) => {
                    close_pending(pending_sender.take(), false);
                    // One that is ending by itself has a moment to do so, for its code.
                    let wait = match ended {
                        Ended::Gone | Ended::CannotStart(_) => TO_END,
                        Ended::NotResponding => Duration::ZERO,
                    };
                    let code = end(child.take(), wait);
                    let why = ended.stopped(code);
                    let mut inner = self.lock();
                    inner.pid = None;
                    // Another page may have asked for the next run already.
                    if inner.run.is_none() {
                        inner.state = match why.clone() {
                            Stopped::CannotStart(why) => HelperState::CannotStart(why),
                            why => HelperState::Stopped(why),
                        };
                    }
                    drop(inner);
                    tracing::warn!(?why, "the web helper has ended");
                    stop_all(&surfaces, &why);
                }
                Step::Idle(to_helper) => {
                    close_pending(pending_sender.take(), true);
                    shut_down(to_helper);
                    end(child.take(), TO_END);
                    self.lock().pid = None;
                }
                Step::End(to_helper, surfaces) => {
                    close_pending(pending_sender.take(), true);
                    if let Some(to_helper) = to_helper {
                        shut_down(to_helper);
                    }
                    stop_all(&surfaces, &Stopped::HostEnded);
                    end(child.take(), TO_END_NOW);
                    self.pump.end();
                    return;
                }
            }
        }
    }

    /// Reads what the helper says until it says nothing more.
    fn listen(
        self: Arc<Self>,
        number: u64,
        mut from_helper: Receiver,
        pending_sender: Arc<Mutex<Option<Sender>>>,
        messages: mpsc::Receiver<Outgoing>,
    ) {
        let mut messages = Some(messages);
        let ended = loop {
            let packet = match from_helper.receive::<ToHost>() {
                Ok(Some(packet)) => packet,
                Ok(None) => break Ended::Gone,
                Err(error) => {
                    tracing::warn!(%error, "the web helper's channel broke");
                    break Ended::Gone;
                }
            };
            let Packet { message, bytes, .. } = packet;
            match message {
                ToHost::Hello { protocol, engine } => {
                    if protocol != PROTOCOL {
                        break Ended::CannotStart(CannotStart::WrongVersion);
                    }
                    tracing::info!(engine, "the web helper starts");
                }
                ToHost::CannotStart { why } => break Ended::CannotStart(why.into()),
                ToHost::Ready => {
                    let queued = {
                        let mut inner = self.lock();
                        let run = inner.run.as_mut().filter(|run| run.number == number);
                        let Some(run) = run else {
                            return;
                        };
                        run.ready = true;
                        let queued = Arc::clone(&run.queued);
                        inner.state = HelperState::Running;
                        if inner.surfaces.is_empty() {
                            inner.idle_since = Instant::now();
                        }
                        self.news.notify_one();
                        queued
                    };
                    if let (Some(sender), Some(messages)) =
                        (pending_sender.lock().unwrap().take(), messages.take())
                    {
                        spawn("web helper out", move || write(sender, messages, &queued));
                    }
                }
                ToHost::Sandbox(report) => {
                    let confined = report.renderers_confined;
                    let saw_page = report.processes.iter().any(|(kind, _)| kind == "page");
                    let mut inner = self.lock();
                    if let Some(run) = inner.run.as_mut().filter(|run| run.number == number) {
                        run.confined = confined;
                        inner.sandbox = Some(report);
                    }
                    drop(inner);
                    if !confined && saw_page {
                        break Ended::CannotStart(CannotStart::SandboxOff);
                    }
                }
                message => self.told(number, message, &bytes),
            }
        };
        self.ended(number, ended);
    }

    /// Something about one page.
    fn told(&self, number: u64, message: ToHost, bytes: &[u8]) {
        let find = |id: SurfaceId| {
            let inner = self.lock();
            let run = inner.run.as_ref().filter(|run| run.number == number)?;
            // Nothing a page shows, plays or says is taken from a process not seen to be confined.
            run.confined.then(|| inner.surfaces.get(&id).cloned())?
        };
        let tell = |id: SurfaceId, event: SurfaceEvent| {
            if let Some(surface) = find(id) {
                surface.tell(event);
            }
        };
        match message {
            ToHost::Painted { surface, picture } => {
                if find(surface).is_some_and(|surface| surface.painted(&picture)) {
                    self.pump.wake();
                }
            }
            ToHost::Sounding { surface, on } => {
                if let Some(surface) = find(surface) {
                    surface.sounding(on);
                    self.pump.wake();
                }
            }
            ToHost::Posted { surface } => {
                let answer = find(surface).and_then(|surface| surface.posted(bytes));
                if let Some(bytes) = answer {
                    self.send(Outgoing {
                        message: ToHelper::Post { surface },
                        bytes,
                        memory: None,
                    });
                }
            }
            ToHost::Cursor { surface, cursor } => tell(surface, SurfaceEvent::Cursor(cursor)),
            ToHost::Tooltip { surface, text } => tell(surface, SurfaceEvent::Tooltip(text)),
            ToHost::TextField { surface, focused } => {
                tell(surface, SurfaceEvent::TextField(focused));
            }
            ToHost::Composing {
                surface,
                characters,
            } => tell(surface, SurfaceEvent::Composing(characters)),
            ToHost::Selected { surface, text } => {
                if let Some(surface) = find(surface) {
                    surface.selected(text);
                }
            }
            ToHost::OpenExternal {
                surface,
                url,
                by_user,
            } => {
                // The helper checks this too, but it is the client that would open it.
                if is_allowed_external_url(&url) {
                    tell(surface, SurfaceEvent::OpenExternal { url, by_user });
                }
            }
            ToHost::Crashed { surface, why } => {
                let gone = self.lock().surfaces.get(&surface).cloned();
                self.closed(surface);
                self.send(Outgoing {
                    message: ToHelper::Close { surface },
                    bytes: Vec::new(),
                    memory: None,
                });
                if let Some(gone) = gone {
                    gone.stop(Stopped::PageCrashed(why));
                }
            }
            ToHost::Closed { .. }
            | ToHost::Hello { .. }
            | ToHost::Ready
            | ToHost::CannotStart { .. }
            | ToHost::Sandbox(_) => {}
        }
    }
}

impl Ended {
    fn stopped(&self, code: Option<i32>) -> Stopped {
        match self {
            Self::Gone => Stopped::Exited { code },
            Self::NotResponding => Stopped::NotResponding,
            Self::CannotStart(why) => Stopped::CannotStart(why.clone()),
        }
    }
}

fn stop_all(surfaces: &[Arc<Shared>], why: &Stopped) {
    for surface in surfaces {
        surface.stop(why.clone());
    }
}

/// Asks the helper to end, after what was sent before. The channel closes behind it.
fn shut_down(to_helper: mpsc::Sender<Outgoing>) {
    let _ = to_helper.send(Outgoing {
        message: ToHelper::Shutdown,
        bytes: Vec::new(),
        memory: None,
    });
}

/// Closes a sender that was never handed to the writer thread, optionally writing `Shutdown` first.
fn close_pending(pending: Option<Arc<Mutex<Option<Sender>>>>, send_shutdown: bool) {
    if let Some(mut sender) = pending.and_then(|pending| pending.lock().unwrap().take())
        && send_shutdown
    {
        let _ = sender.send(&ToHelper::Shutdown, &[], None);
    }
}

/// Waits for the helper to be gone and ends it if it takes longer. Its code, if it has one.
fn end(child: Option<os::Child>, wait: Duration) -> Option<i32> {
    child?.end(wait)
}

fn write(mut sender: Sender, messages: mpsc::Receiver<Outgoing>, queued: &AtomicUsize) {
    for message in messages {
        let Outgoing {
            message,
            bytes,
            memory,
        } = message;
        let len = bytes.len() + size_of::<Outgoing>();
        match sender.send(&message, &bytes, memory.as_deref()) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
                tracing::warn!(
                    len,
                    "a message for a web page is too large and was not sent"
                );
            }
            // The helper has gone; the thread that reads sees it too.
            Err(_) => return,
        }
        queued.fetch_sub(len, Ordering::Relaxed);
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    let thread = std::thread::Builder::new().name(name.to_owned());
    thread.spawn(work).expect("the system starts a thread")
}

/// Every web page of the client, and the helper that draws them. One for the whole client.
///
/// Dropping it ends the helper, waiting for half a second at most, and stops every page.
pub struct WebHost {
    host: Arc<Host>,
    threads: Vec<JoinHandle<()>>,
}

impl WebHost {
    /// Starts nothing but two threads that sleep. `on_state` hears of every change of the helper's
    /// state, on one of them; when several follow at once, of the last.
    pub fn new(config: HostConfig, on_state: impl Fn(HelperState) + Send + Sync + 'static) -> Self {
        let host = Arc::new(Host {
            config,
            on_state: Box::new(on_state),
            inner: Mutex::new(Inner {
                state: HelperState::NotStarted,
                run: None,
                runs: 0,
                opened: 0,
                surfaces: BTreeMap::new(),
                idle_since: Instant::now(),
                ending: false,
                sandbox: None,
                pid: None,
            }),
            news: Condvar::new(),
            pump: Pump::default(),
        });
        let (watching, pumping) = (Arc::clone(&host), Arc::clone(&host));
        let threads = vec![
            spawn("web helper", move || watching.supervise()),
            spawn("web pages", move || pumping.pump.run()),
        ];
        Self { host, threads }
    }

    /// Starts the helper if it does not run, for a page that may be opened soon, and keeps it for as
    /// long as an idle one stays.
    pub fn warm_up(&self) {
        self.host.warm_up();
    }

    /// Opens a page, starting the helper if it does not run. `events` hears of it until the surface
    /// is dropped, or stops.
    pub fn open(
        &self,
        spec: SurfaceSpec,
        events: impl Fn(SurfaceEvent) + Send + Sync + 'static,
    ) -> Result<Surface, OpenError> {
        let id = {
            let mut inner = self.host.lock();
            inner.opened += 1;
            SurfaceId(inner.opened)
        };
        Surface::open(Arc::clone(&self.host), id, spec, Box::new(events))
    }

    pub fn state(&self) -> HelperState {
        self.host.lock().state.clone()
    }

    /// How late the output device plays what it is given. Pages' pictures wait this much longer for
    /// their sound.
    pub fn set_output_delay(&self, delay: Duration) {
        self.host.pump.set_output_delay(delay);
    }

    /// What confines the helper's processes, as last seen by the helper: None before it has run a
    /// page.
    pub fn sandbox(&self) -> Option<SandboxReport> {
        self.host.lock().sandbox.clone()
    }

    /// The helper's process, while there is one.
    pub fn helper_pid(&self) -> Option<u32> {
        self.host.lock().pid
    }
}

impl Drop for WebHost {
    fn drop(&mut self) {
        self.host.lock().ending = true;
        self.host.news.notify_one();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_url_validation_rejects_disallowed_urls() {
        assert!(is_allowed_external_url("https://example.com/path?a=1"));
        assert!(is_allowed_external_url("http://example.com"));

        let at_limit = format!(
            "https://example.com/{}",
            "a".repeat(LONGEST_EXTERNAL_URL - "https://example.com/".len())
        );
        assert_eq!(at_limit.len(), LONGEST_EXTERNAL_URL);
        assert!(is_allowed_external_url(&at_limit));

        let over_limit = format!("{at_limit}a");
        assert!(!is_allowed_external_url(&over_limit));

        for disallowed in [
            SHELL_ORIGIN,
            "https://shell.invalid/1",
            "https://example.com/a\nb",
            "https://example.com/a\rb",
            "https://example.com/a\tb",
            "https://example.com/a\0b",
            "https://example.com/\x7f",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:user@example.com",
            "chrome://version",
        ] {
            assert!(!is_allowed_external_url(disallowed), "{disallowed:?}");
        }
    }
}
