//! Servers of the tests' own and a chat core beside them. The servers use blocking sockets on
//! threads of their own, so that nothing they do counts as work of the runtime under test.
#![allow(dead_code, reason = "each test file uses its own part")]

use std::{
    fmt::Write as _,
    io::{Cursor, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use pylon_call_core::{
    AccountSession, AuthTiming, BusConfig, BusEvent, BusSnapshot, EventBus, SessionLifecycle,
    SessionLifecycleSink, auth::default_tls_config,
};
use pylon_chat_api::{ChatCommand, ChatCore, ChatEvent, Epoch, Snowflake};
use pylon_chat_core::{ChatConfig, ChatHandle, chat_channel, run_chat};
use pylon_voice_signal::events::{EventFrame, Ready, ReadyChat, ServerInfo, op};
use serde_json::{Value, json};
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    task::JoinHandle,
};

pub const WAIT: Duration = Duration::from_secs(20);
pub const PASSWORD: &str = "pw-of-the-login";

pub fn id(text: &str) -> Snowflake {
    Snowflake::parse(text).unwrap()
}

/// One request, its body still to be read.
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    stream: TcpStream,
    left: usize,
    /// The body, when it was read before anybody asked for it.
    ahead: Cursor<Vec<u8>>,
}

impl Request {
    fn read_head(mut stream: TcpStream) -> Option<Self> {
        let mut head = Vec::new();
        let mut byte = [0u8];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).ok()? == 0 {
                return None;
            }
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap();
        let mut lines = head.lines();
        let mut first = lines.next()?.split(' ');
        let (method, path) = (first.next()?.to_owned(), first.next()?.to_owned());
        let headers: Vec<_> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        let mut request = Self {
            method,
            path,
            headers,
            stream,
            left: 0,
            ahead: Cursor::default(),
        };
        request.left = request
            .header("content-length")
            .map_or(0, |length| length.parse().unwrap());
        Some(request)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let mut headers = self.headers.iter();
        headers
            .find(|(it, _)| it == name)
            .map(|(_, value)| value.as_str())
    }

    /// Some more of the body. 0 at its end, an error when the client is gone.
    pub fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let ahead = self.ahead.read(into)?;
        if ahead > 0 {
            return Ok(ahead);
        }
        let most = into.len().min(self.left);
        if most == 0 {
            return Ok(0);
        }
        let read = self.stream.read(&mut into[..most])?;
        if read == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= read;
        Ok(read)
    }

    pub fn body(&mut self) -> std::io::Result<Vec<u8>> {
        let mut body = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match self.read(&mut chunk)? {
                0 => return Ok(body),
                read => body.extend_from_slice(&chunk[..read]),
            }
        }
    }

    /// Takes the body off the socket now, for whoever asks for it later.
    pub fn read_ahead(&mut self) {
        self.ahead = Cursor::new(self.body().unwrap_or_default());
    }

    pub fn body_json(&mut self) -> Value {
        serde_json::from_slice(&self.body().unwrap()).unwrap()
    }

    pub fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(bytes)
    }

    pub fn head(&mut self, status: u16, headers: &str) -> std::io::Result<()> {
        let head = format!("HTTP/1.1 {status} Said\r\nConnection: close\r\n{headers}\r\n");
        self.send(head.as_bytes())
    }

    /// Answers once the rest of the request is read: closing a connection with some of it unread
    /// resets it, and under Windows the answer is then lost on the way.
    pub fn answer(&mut self, status: u16, body: &[u8]) {
        let _ = self.body();
        let _ = self.head(status, &format!("Content-Length: {}\r\n", body.len()));
        let _ = self.send(body);
    }

    pub fn answer_json(&mut self, status: u16, body: Value) {
        self.answer(status, body.to_string().as_bytes());
    }

    /// Whether the client closes the connection within the wait.
    pub fn is_given_up(&mut self) -> bool {
        self.stream.set_read_timeout(Some(WAIT)).unwrap();
        let mut rest = [0u8; 64 * 1024];
        loop {
            match self.stream.read(&mut rest) {
                Ok(0) => return true,
                Ok(_) => {}
                // That the other side went away reads differently by system, and by what was
                // still on its way: an end, a reset, an abort (Windows) or a broken pipe. Anything
                // else, the wait running out among it, is no sign of it.
                Err(error) => {
                    return matches!(
                        error.kind(),
                        ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                            | ErrorKind::UnexpectedEof
                            | ErrorKind::BrokenPipe
                    );
                }
            }
        }
    }
}

/// Starts a server that gives every request to `handler`, each on a thread of its own, but for the
/// login and the renewal of tokens. The access tokens are "at-1", "at-2", ...
pub fn serve(handler: impl Fn(Request) + Send + Sync + 'static) -> String {
    serve_ahead(0, handler)
}

/// `serve` with a server whose clock is `ahead_ms` ahead of this machine's.
pub fn serve_ahead(ahead_ms: u64, handler: impl Fn(Request) + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handler = Arc::new(handler);
    let tokens = Arc::new(AtomicU64::new(0));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let (handler, tokens) = (Arc::clone(&handler), Arc::clone(&tokens));
            thread::spawn(move || {
                let Some(mut request) = Request::read_head(stream.unwrap()) else {
                    return;
                };
                if request.path != "/auth/login" && request.path != "/auth/refresh" {
                    return handler(request);
                }
                let _ = request.body();
                let number = tokens.fetch_add(1, Ordering::SeqCst) + 1;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64;
                let answer = json!({
                    "access_token": format!("at-{number}"), "access_expires_at": now + 900_000,
                    "refresh_token": format!("rt-{number}"), "refresh_expires_at": now + 9_000_000,
                    "server_time": now + ahead_ms, "client": { "id": "7", "name": "me" },
                });
                request.answer_json(200, answer);
            });
        }
    });
    base
}

pub async fn log_in(base: &str) -> AccountSession {
    AccountSession::login_at_base(
        &default_tls_config(),
        base.into(),
        "me",
        PASSWORD,
        "Test",
        AuthTiming::default(),
    )
    .await
    .unwrap()
}

/// A chat core and what it says.
pub struct Chat {
    pub handle: ChatHandle,
    pub lifecycle: SessionLifecycleSink,
    pub events: UnboundedReceiver<(Epoch, ChatEvent)>,
    pub runner: JoinHandle<()>,
}

impl Chat {
    pub fn start() -> Self {
        Self::start_at(None)
    }

    pub fn start_at(api_base: Option<String>) -> Self {
        let (handle, inbox) = chat_channel();
        let (tx, events) = unbounded_channel();
        let config = ChatConfig {
            device_name: "Pylon Test".into(),
            api_base,
        };
        let sink = Arc::new(move |epoch, event| {
            let _ = tx.send((epoch, event));
        });
        Self {
            lifecycle: handle.lifecycle_sink(),
            handle,
            events,
            runner: tokio::spawn(run_chat(config, inbox, sink)),
        }
    }

    pub fn tell(&self, event: SessionLifecycle) {
        (self.lifecycle)(event);
    }

    /// Begins a session whose event socket the test plays itself.
    pub fn online(&self, epoch: Epoch, account: AccountSession) -> UnboundedSender<BusEvent> {
        let (tap, bus_events) = unbounded_channel();
        let bus = EventBus::start(
            default_tls_config(),
            account.clone(),
            BusConfig {
                ws_url: "ws://127.0.0.1:1/ws".into(),
                ..BusConfig::for_host("nowhere.test")
            },
        );
        self.tell(SessionLifecycle::Online {
            epoch,
            server: "nowhere.test".into(),
            me: id("7"),
            account,
            bus_sender: bus.sender(),
            bus_events,
        });
        tap
    }

    /// Signs in at `base` and waits for the session to open.
    pub async fn signed_in(&mut self, base: &str) -> UnboundedSender<BusEvent> {
        let tap = self.online(1, log_in(base).await);
        let opened = self.next().await;
        assert!(matches!(opened, ChatEvent::SessionOpened { me } if me == id("7")));
        tap
    }

    pub fn send(&self, command: ChatCommand) {
        self.handle.send(1, command);
    }

    pub async fn next_of_any(&mut self) -> (Epoch, ChatEvent) {
        tokio::time::timeout(WAIT, self.events.recv())
            .await
            .expect("timed out waiting for an event")
            .expect("the core ended")
    }

    pub async fn next(&mut self) -> ChatEvent {
        self.next_of_any().await.1
    }

    pub async fn nothing_for(&mut self, time: Duration) {
        if let Ok(event) = tokio::time::timeout(time, self.events.recv()).await {
            panic!("said {event:?}");
        }
    }
}

pub fn server_info(value: Value) -> ServerInfo {
    serde_json::from_value(value).unwrap()
}

pub fn dispatch(kind: &str, data: Value) -> BusEvent {
    BusEvent::Frame(EventFrame {
        op: op::DISPATCH,
        data,
        nonce: None,
        seq: Some(1),
        event: Some(kind.into()),
    })
}

/// A Ready as the event bus tells it.
pub fn ready(data: Value, was_resync: bool) -> BusEvent {
    let ready: Ready = serde_json::from_value(data.clone()).unwrap();
    let chat: ReadyChat = serde_json::from_value(data).unwrap();
    let mut snapshot = BusSnapshot::from_ready(&ready);
    snapshot.chat = Arc::new(chat);
    BusEvent::Ready {
        ready: Box::new(ready),
        was_resync,
        snapshot: Box::new(snapshot),
    }
}

/// A folder of the test's own, deleted at its end.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("pylon-chat-core-{}-{number}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    pub fn names(&self) -> Vec<String> {
        let entries = std::fs::read_dir(&self.0).unwrap();
        let name = |entry: std::io::Result<std::fs::DirEntry>| {
            entry.unwrap().file_name().into_string().unwrap()
        };
        entries.map(name).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Makes a file of `size` bytes without holding them.
pub fn large_file(path: &Path, size: u64) {
    let mut file = std::fs::File::create(path).unwrap();
    let block: Vec<u8> = (0..64 * 1024).map(|n| (n % 251) as u8).collect();
    let mut left = size;
    while left > 0 {
        let now = left.min(block.len() as u64);
        file.write_all(&block[..now as usize]).unwrap();
        left -= now;
    }
}

pub type Lines = Arc<Mutex<Vec<(tracing::Level, String)>>>;

/// Every log line of this test program from the first call on, whatever its level.
pub fn logs() -> Lines {
    static LINES: OnceLock<Lines> = OnceLock::new();
    let lines = LINES.get_or_init(|| {
        let lines = Arc::default();
        tracing::subscriber::set_global_default(Recorder(Arc::clone(&lines))).unwrap();
        lines
    });
    Arc::clone(lines)
}

struct Recorder(Lines);

struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, " {field}={value:?}");
    }
}

impl tracing::Subscriber for Recorder {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut fields = Fields(String::new());
        span.record(&mut fields);
        let line = (*span.metadata().level(), fields.0);
        self.0.lock().unwrap().push(line);
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields(event.metadata().target().to_owned());
        event.record(&mut fields);
        let line = (*event.metadata().level(), fields.0);
        self.0.lock().unwrap().push(line);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}
