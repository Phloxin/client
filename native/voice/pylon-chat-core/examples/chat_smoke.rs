//! Runs the chat core against a real server, headless, and says PASS or FAIL for each thing it
//! asks of it. It signs in two test accounts through the call core, with made-up audio devices and
//! no video, and joins no voice channel. It works in one text chat and the DM of the two accounts,
//! through a proxy of its own that writes down what the server says and lets nothing else through.
//! Everything it makes it deletes again, and what it changes it puts back.
//!
//! `PYLON_SMOKE_PASSWORD_1`, `PYLON_SMOKE_PASSWORD_2`: the accounts' passwords.
//! `PYLON_SMOKE_OUT`: a folder for what it wrote down, and for the files it saves.
//! `PYLON_SMOKE_GONE`, if set: URLs of files an earlier run made, which have to be gone.

#[path = "chat_smoke/proxy.rs"]
mod proxy;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use pylon_call_api::{AccountState, ClientCommand, ClientEvent, Secret as CallSecret};
use pylon_call_core::{AudioBackend, ClientConfig, TestRoutes, run_client_with_lifecycle};
use pylon_chat_api::{
    ChatCommand, ChatCore, ChatEvent, ClientId, Epoch, FileFilter, FileId, Message, MessageId,
    MessageKind, NO_SESSION, PendingUpload, PresenceKind, ProfileExtra, RequestError, Secret,
    ServerLimits, Snowflake, UploadSource,
};
use pylon_chat_core::{ChatConfig, ChatHandle, chat_channel, run_chat};
use serde_json::json;
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    task::JoinHandle,
    time::{Instant, sleep, timeout_at},
};

use crate::proxy::{Proxy, Scope};

const BACKEND: &str = "127.0.0.1:3000";
/// The text chat of the test channel `harness-c1`.
const CHANNEL: &str = "390949465667665920";
/// The two test accounts that may be used, and their ids.
const ACCOUNTS: [(&str, &str); 2] = [
    ("e2e-5", "390935916929089536"),
    ("e2e-6", "390935935388221440"),
];
/// Between any two requests that sign in or out: the server limits them.
const AUTH_GAP: Duration = Duration::from_secs(2);
const WAIT: Duration = Duration::from_secs(20);
/// Several code points joined into one emoji, so that the path it goes into has to be escaped.
const EMOJI: &str = "\u{1F469}\u{200D}\u{1F4BB}";

fn id(text: &str) -> Snowflake {
    Snowflake::parse(text).expect("an id")
}

#[derive(Default)]
struct Report(Vec<(String, bool, String)>);

impl Report {
    fn step(&mut self, name: &str, result: Result<(), String>) -> bool {
        let (ok, why) = match result {
            Ok(()) => (true, String::new()),
            Err(why) => (false, why),
        };
        println!(
            "{} {name}{}{why}",
            if ok { "PASS" } else { "FAIL" },
            if ok { "" } else { ": " }
        );
        self.0.push((name.to_owned(), ok, why));
        ok
    }
}

fn check(holds: bool, why: impl Into<String>) -> Result<(), String> {
    if holds { Ok(()) } else { Err(why.into()) }
}

fn why(error: &RequestError) -> String {
    format!("{error:?}")
}

/// One account, signed in the way the program signs in.
struct Client {
    commands: UnboundedSender<ClientCommand>,
    account: UnboundedReceiver<AccountState>,
    call_core: JoinHandle<()>,
    chat_core: JoinHandle<()>,
    chat: ChatHandle,
    events: UnboundedReceiver<(Epoch, ChatEvent)>,
    epoch: Epoch,
    /// What came and was not waited for yet.
    held: Vec<ChatEvent>,
    next_request: u64,
}

impl Client {
    fn start(proxy: &Proxy, settings: PathBuf) -> Self {
        let base = format!("http://{}", proxy.address);
        let (commands, asked) = unbounded_channel();
        let (states, account) = unbounded_channel();
        let (chat, inbox) = chat_channel();
        let (tell, events) = unbounded_channel();
        let chat_config = ChatConfig {
            device_name: "Pylon chat smoke".into(),
            api_base: Some(base.clone()),
        };
        let chat_core = tokio::spawn(run_chat(
            chat_config,
            inbox,
            Arc::new(move |epoch, event| {
                let _ = tell.send((epoch, event));
            }),
        ));
        let config = ClientConfig {
            settings_path: settings,
            device_name: "Pylon chat smoke".into(),
            video_output: None,
            on_refresh_token: None,
            audio_backend: AudioBackend::Test,
            via: TestRoutes {
                api_base: Some(base),
                ws_url: Some(format!("ws://{}/ws?v=1", proxy.address)),
                ..TestRoutes::default()
            },
        };
        let call_core = tokio::spawn(run_client_with_lifecycle(
            config,
            "chat-smoke".into(),
            chat.lifecycle_sink(),
            asked,
            Arc::new(move |event| {
                if let ClientEvent::Account(state) = event {
                    let _ = states.send(state);
                }
            }),
        ));
        Self {
            commands,
            account,
            call_core,
            chat_core,
            chat,
            events,
            epoch: NO_SESSION,
            held: Vec::new(),
            next_request: 0,
        }
    }

    fn sign_in(&self, server: &str, user: &str, password: String) {
        let _ = self.commands.send(ClientCommand::SignIn {
            server: server.into(),
            user: user.into(),
            password: CallSecret::new(password),
        });
    }

    fn request(&mut self) -> u64 {
        self.next_request += 1;
        self.next_request
    }

    fn send(&self, command: ChatCommand) {
        self.chat.send(self.epoch, command);
    }

    /// Forgets what has come so far, so that only what follows can be found.
    fn forget(&mut self) {
        while self.events.try_recv().is_ok() {}
        self.held.clear();
    }

    /// The first event, of those held or to come, that `pick` takes.
    async fn wait<T>(&mut self, mut pick: impl FnMut(&ChatEvent) -> Option<T>) -> Option<T> {
        for at in 0..self.held.len() {
            if let Some(found) = pick(&self.held[at]) {
                self.held.remove(at);
                return Some(found);
            }
        }
        let until = Instant::now() + WAIT;
        loop {
            let (epoch, event) = timeout_at(until, self.events.recv()).await.ok()??;
            if let ChatEvent::SessionOpened { .. } = event {
                self.epoch = epoch;
            }
            match pick(&event) {
                Some(found) => return Some(found),
                None => self.held.push(event),
            }
        }
    }

    async fn sent(
        &mut self,
        channel: &Snowflake,
        content: &str,
        reply_to: Option<MessageId>,
        attachments: Vec<PendingUpload>,
    ) -> Result<MessageId, String> {
        let req_id = self.request();
        self.send(ChatCommand::SendMessage {
            req_id,
            channel: channel.clone(),
            content: content.into(),
            reply_to,
            attachments,
        });
        self.send_ended(req_id).await
    }

    async fn send_ended(&mut self, req_id: u64) -> Result<MessageId, String> {
        self.wait(|event| match event {
            ChatEvent::SendDone {
                req_id: got,
                message_id,
                ..
            } if *got == req_id => Some(Ok(message_id.clone())),
            ChatEvent::SendFailed {
                req_id: got, error, ..
            } if *got == req_id => Some(Err(why(error))),
            _ => None,
        })
        .await
        .unwrap_or_else(|| Err("no answer to the send".into()))
    }

    /// The message `wanted` as it is told to everybody, when `test` holds for it.
    async fn created(
        &mut self,
        wanted: &MessageId,
        test: impl Fn(&Message) -> bool,
    ) -> Option<Message> {
        self.wait(|event| match event {
            ChatEvent::MessageCreated(message) if message.id == *wanted && test(message) => {
                Some(message.clone())
            }
            _ => None,
        })
        .await
    }

    async fn updated(
        &mut self,
        wanted: &MessageId,
        test: impl Fn(&Message) -> bool,
    ) -> Option<Message> {
        self.wait(|event| match event {
            ChatEvent::MessageUpdated { message, .. } if message.id == *wanted && test(message) => {
                Some(message.clone())
            }
            _ => None,
        })
        .await
    }

    async fn extra(
        &mut self,
        who: &ClientId,
        test: impl Fn(&ProfileExtra) -> bool,
    ) -> Option<ProfileExtra> {
        self.wait(|event| match event {
            ChatEvent::ExtraChanged { client, extra } if client == who && test(extra) => {
                Some(extra.clone())
            }
            _ => None,
        })
        .await
    }

    /// Any page: its messages and its flags.
    async fn page(
        &mut self,
        command: impl FnOnce(u64) -> ChatCommand,
    ) -> Result<(Vec<Message>, bool, bool), String> {
        let req_id = self.request();
        self.send(command(req_id));
        self.wait(|event| {
            let (got, result) = match event {
                ChatEvent::LatestPage { req_id, result, .. }
                | ChatEvent::OlderPage { req_id, result, .. }
                | ChatEvent::NewerPage { req_id, result, .. } => {
                    (*req_id, result.clone().map(|(page, end)| (page, end, end)))
                }
                ChatEvent::AroundPage { req_id, result, .. } => (*req_id, result.clone()),
                _ => return None,
            };
            (got == req_id).then(|| result.map_err(|error| why(&error)))
        })
        .await
        .unwrap_or_else(|| Err("no page came".into()))
    }

    async fn files(
        &mut self,
        channel: &Snowflake,
        query: &str,
        filter: FileFilter,
    ) -> Result<Vec<pylon_chat_api::ChannelFileEntry>, String> {
        let req_id = self.request();
        self.send(ChatCommand::ListChannelFiles {
            req_id,
            channel: channel.clone(),
            before: None,
            query: query.into(),
            filter,
        });
        self.wait(|event| match event {
            ChatEvent::ChannelFilesPage {
                req_id: got,
                result,
                ..
            } if *got == req_id => Some(result.clone().map(|it| it.0).map_err(|error| why(&error))),
            _ => None,
        })
        .await
        .unwrap_or_else(|| Err("no list came".into()))
    }

    async fn file_op(&mut self, command: ChatCommand, file: &FileId) -> Result<(), String> {
        self.send(command);
        self.wait(|event| match event {
            ChatEvent::FileOpResult {
                file_id, result, ..
            } if file_id == file => Some(result.clone().map_err(|error| why(&error))),
            _ => None,
        })
        .await
        .unwrap_or_else(|| Err("no answer".into()))
    }

    async fn bytes(&mut self, url: &str) -> Result<Vec<u8>, RequestError> {
        self.send(ChatCommand::FetchAttachmentBytes {
            url: url.into(),
            max_bytes: 1 << 20,
        });
        self.wait(|event| match event {
            ChatEvent::AttachmentBytes { url: got, result } if got == url => {
                Some(result.clone().map(|bytes| bytes.to_vec()))
            }
            _ => None,
        })
        .await
        .unwrap_or_else(|| Err(RequestError::Local("no answer".into())))
    }

    /// Whether a refusal of one of these requests came in the next moment.
    async fn refused(&mut self) -> Option<String> {
        sleep(Duration::from_millis(500)).await;
        while let Ok((_, event)) = self.events.try_recv() {
            self.held.push(event);
        }
        self.held.iter().find_map(|event| match event {
            ChatEvent::EditFailed { error, .. }
            | ChatEvent::DeleteFailed { error, .. }
            | ChatEvent::ReactionFailed { error, .. }
            | ChatEvent::SelfPatchFailed { error, .. } => Some(why(error)),
            ChatEvent::PresenceFailed { message } => Some(message.clone()),
            ChatEvent::ServerError { code, message } => Some(format!("{code}: {message}")),
            _ => None,
        })
    }

    async fn sign_out(&mut self) -> Result<(), String> {
        // What was said of the account before, the signed-out start of the program too.
        while self.account.try_recv().is_ok() {}
        let _ = self.commands.send(ClientCommand::SignOut);
        let closed = self
            .wait(|event| matches!(event, ChatEvent::SessionClosed).then_some(()))
            .await;
        let out = timeout_at(Instant::now() + WAIT, async {
            while let Some(state) = self.account.recv().await {
                if let AccountState::SignedOut(error) = state {
                    return error.is_none();
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        check(closed.is_some(), "the chat session did not close")?;
        check(out, "the call core did not say it is signed out")
    }

    async fn end(self) {
        let _ = self.commands.send(ClientCommand::Shutdown);
        let _ = timeout_at(Instant::now() + WAIT, self.call_core).await;
        drop(self.chat);
        drop(self.commands);
        let _ = timeout_at(Instant::now() + Duration::from_secs(5), self.chat_core).await;
    }
}

/// A few KB of text, with letters beyond ASCII.
fn text_file(run: u64) -> Vec<u8> {
    let mut text = format!("chat smoke {run}\n");
    for line in 0..100 {
        text += &format!("rad {line}: blåbär, ägg, smörgås, 1+1=2 & 100%\n");
    }
    text.into_bytes()
}

/// A 40 by 40 picture, a colour ramp, as a PNG with its pixels stored as they are.
fn png() -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        !bytes.iter().fold(!0u32, |mut crc, byte| {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = crc >> 1 ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
            }
            crc
        })
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    const SIDE: u32 = 40;
    let mut rows = Vec::new();
    for y in 0..SIDE {
        rows.push(0);
        for x in 0..SIDE {
            rows.extend_from_slice(&[(x * 6) as u8, (y * 6) as u8, 128]);
        }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &rows {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    // One stored block, the last one.
    let mut zlib = vec![0x78, 0x01, 0x01];
    zlib.extend_from_slice(&(rows.len() as u16).to_le_bytes());
    zlib.extend_from_slice(&(!(rows.len() as u16)).to_le_bytes());
    zlib.extend_from_slice(&rows);
    zlib.extend_from_slice(&(b << 16 | a).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = [SIDE.to_be_bytes(), SIDE.to_be_bytes()].concat();
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn upload(path: PathBuf, filename: &str, content_type: &str, size: usize) -> PendingUpload {
    PendingUpload {
        source: UploadSource::Path(path),
        filename: filename.into(),
        content_type: content_type.into(),
        size: size as u64,
        description: "made by the chat smoke run".into(),
        public: false,
    }
}

/// What the run made, to be deleted, and what it changed, to be put back.
#[derive(Default)]
struct Made {
    messages: Vec<(Snowflake, MessageId)>,
    files: Vec<(FileId, String)>,
    /// How far the first account had read the channel before.
    read_before: Option<Option<MessageId>>,
    status_before: Option<Option<String>>,
    about_before: Option<Option<String>>,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let passwords = [
        std::env::var("PYLON_SMOKE_PASSWORD_1").expect("PYLON_SMOKE_PASSWORD_1"),
        std::env::var("PYLON_SMOKE_PASSWORD_2").expect("PYLON_SMOKE_PASSWORD_2"),
    ];
    let out = PathBuf::from(std::env::var_os("PYLON_SMOKE_OUT").expect("PYLON_SMOKE_OUT"));
    std::fs::create_dir_all(&out).expect("the output folder");
    if let Err(error) = std::net::TcpStream::connect(BACKEND) {
        println!("FAIL the server does not answer at {BACKEND}: {error}");
        std::process::exit(2);
    }
    let run = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock")
        .as_secs();
    let scope = Arc::new(Scope {
        channel: CHANNEL,
        accounts: [ACCOUNTS[0].1, ACCOUNTS[1].1],
        dm: Mutex::new(None),
    });
    let proxies = [0, 1].map(|_| Proxy::start(BACKEND, Arc::clone(&scope)).expect("a proxy"));

    let mut report = Report::default();
    let mut made = Made::default();
    let mut a = Client::start(&proxies[0], out.join("settings-1.json"));
    let mut b = None;

    let signed_a = sign_in(&mut a, &proxies[0], 0, passwords[0].clone()).await;
    let mut ready = None;
    match signed_a {
        Ok(ok) => {
            report.step("account 1 signs in: session, limits, ready", Ok(()));
            ready = Some(ok);
        }
        Err(error) => {
            report.step("account 1 signs in: session, limits, ready", Err(error));
        }
    }
    if ready.is_some() {
        sleep(AUTH_GAP).await;
        let mut second = Client::start(&proxies[1], out.join("settings-2.json"));
        match sign_in(&mut second, &proxies[1], 1, passwords[1].clone()).await {
            Ok(_) => {
                report.step("account 2 signs in: session, limits, ready", Ok(()));
                b = Some(second);
            }
            Err(error) => {
                report.step("account 2 signs in: session, limits, ready", Err(error));
                second.end().await;
            }
        }
    }

    if ready.is_some()
        && let Ok(urls) = std::env::var("PYLON_SMOKE_GONE")
    {
        let mut there = Vec::new();
        for url in urls.split_whitespace() {
            match a.bytes(url).await {
                Err(RequestError::Refused { status: 404, .. }) => {}
                other => there.push(format!("{url}: {:?}", other.map(|it| it.len()))),
            }
        }
        report.step(
            "the files of an earlier run are gone",
            check(there.is_empty(), there.join(", ")),
        );
    }

    if let (Some(ready), Some(b)) = (ready.as_ref(), b.as_mut()) {
        sleep(AUTH_GAP).await;
        exercise(
            &mut report,
            &mut made,
            &mut a,
            b,
            ready,
            &scope,
            &proxies[0],
            &out,
            run,
        )
        .await;
        clean_up(&mut report, &mut made, &mut a, b, ready, &scope, run).await;
    }

    if a.epoch != NO_SESSION {
        sleep(AUTH_GAP).await;
        report.step("account 1 signs out", a.sign_out().await);
    }
    a.end().await;
    if let Some(mut b) = b {
        sleep(AUTH_GAP).await;
        report.step("account 2 signs out", b.sign_out().await);
        b.end().await;
    }

    let mut logged_out = 0;
    let mut refused = Vec::new();
    for (at, proxy) in proxies.iter().enumerate() {
        let record = proxy.record.lock().unwrap();
        logged_out += record
            .exchanges
            .iter()
            .filter(|it| it["path"] == "/auth/logout" && it["status"] == 204)
            .count();
        refused.extend(record.refused.iter().cloned());
        let written = json!({
            "exchanges": record.exchanges, "frames": record.frames, "refused": record.refused,
        });
        let name = out.join(format!("record-{}.json", at + 1));
        std::fs::write(name, format!("{written:#}\n")).expect("the record");
    }
    report.step(
        "the server took both sign-outs",
        check(logged_out == 2, format!("{logged_out} of 2")),
    );
    report.step(
        "nothing was asked for outside the run's channels",
        check(refused.is_empty(), refused.join(", ")),
    );
    let failed = report.0.iter().filter(|it| !it.1).count();
    println!(
        "{} steps, {} passed, {failed} failed",
        report.0.len(),
        report.0.len() - failed
    );
    std::process::exit(i32::from(failed > 0));
}

/// What the first `ReadyChat` of an account told, as far as the run puts it back.
struct Ready {
    read_states: BTreeMap<Snowflake, Option<MessageId>>,
    channels: BTreeMap<Snowflake, Option<MessageId>>,
    extras: BTreeMap<ClientId, ProfileExtra>,
    offset: Option<i64>,
}

async fn sign_in(
    client: &mut Client,
    proxy: &Proxy,
    at: usize,
    password: String,
) -> Result<Ready, String> {
    let (user, account_id) = ACCOUNTS[at];
    client.sign_in(&proxy.address, user, password);
    let me = client
        .wait(|event| match event {
            ChatEvent::SessionOpened { me } => Some(me.clone()),
            _ => None,
        })
        .await
        .ok_or_else(|| {
            let mut states = Vec::new();
            while let Ok(state) = client.account.try_recv() {
                states.push(format!("{state:?}"));
            }
            format!("no session: {}", states.join(", "))
        })?;
    // Nothing may be done with an account other than the two.
    check(me == id(account_id), format!("signed in as {me}"))?;
    let limits: ServerLimits = client
        .wait(|event| match event {
            ChatEvent::ServerLimits(limits) => Some(limits.clone()),
            _ => None,
        })
        .await
        .ok_or("no limits")?;
    check(
        limits.message_content_chars.is_some() && limits.attachment_bytes.is_some(),
        format!("limits without their numbers: {limits:?}"),
    )?;
    client
        .wait(|event| match event {
            ChatEvent::ReadyChat {
                read_states,
                channel_last_message,
                extras,
                server_clock_offset_ms,
                ..
            } => Some(Ready {
                read_states: read_states.clone(),
                channels: channel_last_message.clone(),
                extras: extras.clone(),
                offset: *server_clock_offset_ms,
            }),
            _ => None,
        })
        .await
        .ok_or_else(|| "no ready".into())
}

#[allow(clippy::too_many_arguments)]
async fn exercise(
    report: &mut Report,
    made: &mut Made,
    a: &mut Client,
    b: &mut Client,
    ready: &Ready,
    scope: &Scope,
    proxy: &Proxy,
    out: &Path,
    run: u64,
) {
    let channel = id(CHANNEL);
    let me = id(ACCOUNTS[0].1);
    let other = id(ACCOUNTS[1].1);
    let tag = format!("chat smoke {run}");
    made.read_before = Some(ready.read_states.get(&channel).cloned().flatten());
    let mine = ready.extras.get(&me).cloned().unwrap_or_default();
    made.status_before = Some(mine.status_message.clone());
    made.about_before = Some(mine.about.clone());
    report.step(
        "the server's clock is known",
        check(
            ready.offset.is_some_and(|it| it.abs() < 60_000),
            format!("offset {:?}", ready.offset),
        ),
    );

    // The server, asked without an account.
    let req_id = a.request();
    let probe = ChatCommand::ProbeServer {
        req_id,
        host: proxy.address.clone(),
    };
    a.chat.send(NO_SESSION, probe);
    let probed = a
        .wait(|event| match event {
            ChatEvent::ServerProbed {
                req_id: got,
                result,
            } if *got == req_id => Some(result.clone()),
            _ => None,
        })
        .await;
    report.step(
        "probe the server",
        match probed {
            Some(Ok(probe)) => check(
                probe.limits.attachment_bytes.is_some(),
                "no limits in the answer",
            ),
            Some(Err(error)) => Err(why(&error)),
            None => Err("no answer".into()),
        },
    );

    let newest = a
        .page(|req_id| ChatCommand::LoadLatest {
            req_id,
            channel: channel.clone(),
        })
        .await;
    report.step("load the newest page", newest.map(drop));

    // Two texts in one breath.
    a.forget();
    b.forget();
    let first_text = format!("{tag}: one");
    let second_text = format!("{tag}: two");
    let (first_req, second_req) = (a.request(), a.request());
    for (req_id, content) in [(first_req, &first_text), (second_req, &second_text)] {
        a.send(ChatCommand::SendMessage {
            req_id,
            channel: channel.clone(),
            content: content.clone(),
            reply_to: None,
            attachments: Vec::new(),
        });
    }
    let first = a.send_ended(first_req).await;
    let second = a.send_ended(second_req).await;
    let (first, second) = match (first, second) {
        (Ok(first), Ok(second)) => (first, second),
        (first, second) => {
            made.messages.extend(
                [first.clone(), second.clone()]
                    .into_iter()
                    .flatten()
                    .map(|message| (channel.clone(), message)),
            );
            report.step("send two texts", Err(format!("{first:?} {second:?}")));
            return;
        }
    };
    made.messages.push((channel.clone(), first.clone()));
    made.messages.push((channel.clone(), second.clone()));
    report.step("send two texts", Ok(()));
    report.step(
        "the two texts have ids in the order they were typed",
        check(
            first.as_u64() < second.as_u64(),
            format!("{first} then {second}"),
        ),
    );
    let seen_one = b.created(&first, |it| it.content == first_text).await;
    let seen_two = b.created(&second, |it| it.content == second_text).await;
    report.step(
        "account 2 sees both",
        check(
            seen_one.is_some_and(|it| it.author_id == me) && seen_two.is_some(),
            "not both came",
        ),
    );

    let edited = format!("{tag}: one, edited");
    let req_id = a.request();
    a.send(ChatCommand::EditMessage {
        req_id,
        channel: channel.clone(),
        message: first.clone(),
        content: edited.clone(),
    });
    let seen = b
        .updated(&first, |it| {
            it.content == edited && it.edited_timestamp_ms.is_some()
        })
        .await;
    report.step("edit, seen by account 2", check(seen.is_some(), "not seen"));

    a.send(ChatCommand::ToggleReaction {
        channel: channel.clone(),
        message: first.clone(),
        emoji: EMOJI.into(),
        add: true,
    });
    let reaction = |wanted_added: bool| {
        let (first, me) = (first.clone(), me.clone());
        move |event: &ChatEvent| match event {
            ChatEvent::ReactionChanged {
                message_id,
                emoji,
                client,
                added,
                ..
            } if *message_id == first && *client == me && *added == wanted_added => {
                Some(emoji.clone())
            }
            _ => None,
        }
    };
    let seen = b.wait(reaction(true)).await;
    report.step(
        "react, seen by account 2",
        check(seen.as_deref() == Some(EMOJI), format!("{seen:?}")),
    );
    a.send(ChatCommand::FetchReactors {
        channel: channel.clone(),
        message: first.clone(),
        emoji: EMOJI.into(),
        expected_count: 1,
    });
    let reactors = a
        .wait(|event| match event {
            ChatEvent::ReactorsLoaded { result, .. } => Some(result.clone()),
            _ => None,
        })
        .await;
    report.step(
        "fetch reactors",
        match reactors {
            Some(Ok(ids)) => check(ids == [me.clone()], format!("{ids:?}")),
            Some(Err(error)) => Err(why(&error)),
            None => Err("no answer".into()),
        },
    );
    let react = a
        .page(|req_id| ChatCommand::LoadLatest {
            req_id,
            channel: channel.clone(),
        })
        .await;
    report.step(
        "a page shows the reaction as ours",
        react.and_then(|(page, ..)| {
            let message = page.iter().find(|it| it.id == first);
            let ours = message.is_some_and(|it| {
                it.reactions
                    .iter()
                    .any(|it| it.emoji == EMOJI && it.me && it.count == 1)
            });
            check(ours, "no reaction of ours on it")
        }),
    );
    a.send(ChatCommand::ToggleReaction {
        channel: channel.clone(),
        message: first.clone(),
        emoji: EMOJI.into(),
        add: false,
    });
    let seen = b.wait(reaction(false)).await;
    report.step(
        "unreact, seen by account 2",
        check(seen.is_some(), "not seen"),
    );

    a.send(ChatCommand::AckRead {
        channel: channel.clone(),
        last_message_id: Some(second.clone()),
    });
    let read = a
        .wait(|event| match event {
            ChatEvent::ReadStateUpdated {
                channel: got,
                last_acknowledged_message_id,
            } if *got == channel && *last_acknowledged_message_id == Some(second.clone()) => {
                Some(())
            }
            _ => None,
        })
        .await;
    report.step(
        "acknowledge, told back to account 1",
        check(read.is_some(), "no ReadStateUpdated"),
    );

    a.send(ChatCommand::SendTyping {
        channel: channel.clone(),
    });
    let typing = b
        .wait(|event| match event {
            ChatEvent::TypingStarted {
                channel: got,
                client,
                ..
            } if *got == channel && *client == me => Some(()),
            _ => None,
        })
        .await;
    report.step(
        "typing, seen by account 2",
        check(typing.is_some(), "not seen"),
    );

    // A file of text and a picture, on a reply.
    let text = text_file(run);
    let picture = png();
    let text_name = format!("smoke {run} note #1 & 100% é.txt");
    let picture_name = format!("smoke {run} ramp.png");
    let text_path = out.join("upload.txt");
    let picture_path = out.join("upload.png");
    std::fs::write(&text_path, &text).expect("the text file");
    std::fs::write(&picture_path, &picture).expect("the picture");
    b.forget();
    let with_files = a
        .sent(
            &channel,
            &format!("{tag}: files"),
            Some(first.clone()),
            vec![
                upload(text_path, &text_name, "text/plain", text.len()),
                upload(picture_path, &picture_name, "image/png", picture.len()),
            ],
        )
        .await;
    let with_files = match with_files {
        Ok(it) => it,
        Err(error) => {
            report.step("upload a text file and a PNG", Err(error));
            return;
        }
    };
    made.messages.push((channel.clone(), with_files.clone()));
    report.step("upload a text file and a PNG", Ok(()));
    let progress = a
        .wait(|event| match event {
            ChatEvent::UploadProgress { sent, total, .. } if sent == total => Some(*total),
            _ => None,
        })
        .await;
    report.step(
        "upload progress reaches the total",
        check(progress.is_some(), "no final progress"),
    );
    let seen = b.created(&with_files, |_| true).await;
    let Some(seen) = seen else {
        report.step("account 2 sees the files", Err("not seen".into()));
        return;
    };
    let names: Vec<_> = seen
        .attachments
        .iter()
        .map(|it| (it.filename.clone(), it.content_type.clone(), it.size))
        .collect();
    for file in &seen.attachments {
        made.files.push((file.id.clone(), file.url.clone()));
    }
    report.step(
        "account 2 sees the files, named, typed and sized as sent",
        check(
            matches!(names.as_slice(), [(one, one_type, one_size), (two, two_type, two_size)]
                if *one == text_name && one_type.starts_with("text/plain")
                    && *one_size == text.len() as u64
                    && *two == picture_name && two_type == "image/png"
                    && *two_size == picture.len() as u64),
            format!("{names:?}"),
        ),
    );
    report.step(
        "account 2 sees the reply's preview",
        check(
            seen.reply
                .as_ref()
                .is_some_and(|it| it.message_id == first && !it.deleted && it.content == edited),
            format!("{:?}", seen.reply),
        ),
    );
    let [text_file_id, picture_id] = [0, 1].map(|at| seen.attachments[at].id.clone());
    let [text_url, picture_url] = [0, 1].map(|at| seen.attachments[at].url.clone());

    let listed = a.files(&channel, "", FileFilter::All).await;
    report.step(
        "list the channel's files",
        listed.and_then(|files| {
            let has = |id: &FileId| {
                files.iter().any(|it| {
                    it.file.id == *id && it.message_id == with_files && it.uploader_id == me
                })
            };
            check(has(&text_file_id) && has(&picture_id), "not both listed")
        }),
    );
    let found = a
        .files(
            &channel,
            &format!("{run} note #1 & 100% é"),
            FileFilter::All,
        )
        .await;
    report.step(
        "search the files by a name with spaces, #, &, % and é",
        found.and_then(|files| {
            let ids: Vec<_> = files.iter().map(|it| it.file.id.clone()).collect();
            check(ids == [text_file_id.clone()], format!("found {ids:?}"))
        }),
    );
    for (filter, wanted, not) in [
        (FileFilter::Images, &picture_id, &text_file_id),
        (FileFilter::Text, &text_file_id, &picture_id),
    ] {
        let listed = a.files(&channel, "", filter).await;
        report.step(
            &format!("list the files filtered to {filter:?}"),
            listed.and_then(|files| {
                let has = |id: &FileId| files.iter().any(|it| it.file.id == *id);
                check(has(wanted) && !has(not), "the filter did not filter")
            }),
        );
    }

    b.forget();
    for public in [true, false] {
        let set = ChatCommand::SetFilePublic {
            channel: channel.clone(),
            file_id: picture_id.clone(),
            public,
        };
        let set = a.file_op(set, &picture_id).await;
        let seen = b
            .updated(&with_files, |it| {
                it.attachments.iter().any(|it| {
                    it.id == picture_id && it.public == public && it.share_url.is_some() == public
                })
            })
            .await;
        report.step(
            if public {
                "make a file public, seen by account 2"
            } else {
                "make it private again, seen by account 2"
            },
            set.and_then(|()| check(seen.is_some(), "no update seen")),
        );
    }

    let saved = out.join("downloaded.txt");
    let req_id = a.request();
    a.send(ChatCommand::DownloadFile {
        req_id,
        url: text_url.clone(),
        filename: text_name.clone(),
        dest: saved.clone(),
    });
    let downloaded = a
        .wait(|event| match event {
            ChatEvent::DownloadFinished {
                req_id: got,
                result,
                ..
            } if *got == req_id => Some(result.clone()),
            _ => None,
        })
        .await;
    report.step(
        "download a file, byte for byte",
        match downloaded {
            Some(Ok(path)) => check(
                std::fs::read(path).is_ok_and(|read| read == text),
                "the bytes differ",
            ),
            Some(Err(error)) => Err(why(&error)),
            None => Err("no answer".into()),
        },
    );
    report.step(
        "fetch the picture's bytes, byte for byte",
        match a.bytes(&picture_url).await {
            Ok(bytes) => check(bytes == picture, "the bytes differ"),
            Err(error) => Err(why(&error)),
        },
    );
    a.send(ChatCommand::FetchTextPreview {
        file_id: text_file_id.clone(),
        url: text_url.clone(),
        max_bytes: 100,
    });
    let preview = a
        .wait(|event| match event {
            ChatEvent::TextPreviewLoaded {
                file_id, result, ..
            } if *file_id == text_file_id => Some(result.clone()),
            _ => None,
        })
        .await;
    report.step(
        "fetch the start of the text file",
        match preview {
            Some(Ok((start, more))) => check(
                more && !start.is_empty() && text.starts_with(start.as_bytes()),
                "not the file's start",
            ),
            Some(Err(error)) => Err(why(&error)),
            None => Err("no answer".into()),
        },
    );

    let older = a
        .page(|req_id| ChatCommand::LoadOlder {
            req_id,
            channel: channel.clone(),
            before: second.clone(),
        })
        .await;
    report.step(
        "load older",
        older.and_then(|(page, ..)| {
            let ids: Vec<_> = page.iter().map(|it| &it.id).collect();
            check(
                ids.first() == Some(&&first) && !ids.contains(&&second),
                "not the messages before",
            )
        }),
    );
    let newer = a
        .page(|req_id| ChatCommand::LoadNewer {
            req_id,
            channel: channel.clone(),
            after: first.clone(),
        })
        .await;
    report.step(
        "load newer",
        newer.and_then(|(page, end, _)| {
            let ids: Vec<_> = page.iter().map(|it| &it.id).collect();
            check(
                ids == [&with_files, &second] && end,
                format!("{ids:?}, end {end}"),
            )
        }),
    );
    let around = a
        .page(|req_id| ChatCommand::LoadAround {
            req_id,
            channel: channel.clone(),
            around: second.clone(),
        })
        .await;
    report.step(
        "load around",
        around.and_then(|(page, ..)| {
            let has = |id: &MessageId| page.iter().any(|it| it.id == *id);
            check(
                has(&first) && has(&second) && has(&with_files),
                "not the messages on both sides",
            )
        }),
    );

    // The DM of the two.
    a.send(ChatCommand::OpenDm {
        recipient: other.clone(),
    });
    let opened = a
        .wait(|event| match event {
            ChatEvent::DmOpened { result, .. } => Some(result.clone()),
            _ => None,
        })
        .await;
    let dm = match opened {
        Some(Ok(dm)) => dm,
        Some(Err(error)) => {
            report.step("open the DM", Err(why(&error)));
            return;
        }
        None => {
            report.step("open the DM", Err("no answer".into()));
            return;
        }
    };
    *scope.dm.lock().unwrap() = Some(dm.to_string());
    report.step("open the DM", Ok(()));
    println!(
        "note: the DM was {} before this run",
        if ready.channels.contains_key(&dm) {
            "there"
        } else {
            "not there"
        }
    );
    b.forget();
    let in_dm = a
        .sent(&dm, &format!("{tag}: in the DM"), None, Vec::new())
        .await;
    match in_dm {
        Ok(message) => {
            made.messages.push((dm.clone(), message.clone()));
            let seen = b.created(&message, |it| it.channel_id == dm).await;
            report.step(
                "send in the DM, seen by account 2",
                check(seen.is_some(), "not seen"),
            );
        }
        Err(error) => {
            report.step("send in the DM, seen by account 2", Err(error));
        }
    }
    let note = format!("{tag}: poke");
    a.send(ChatCommand::Poke {
        client: other.clone(),
        content: note.clone(),
    });
    let poked = a
        .wait(|event| match event {
            ChatEvent::PokeResult { result, .. } => Some(result.clone()),
            _ => None,
        })
        .await;
    let seen = b
        .wait(|event| match event {
            ChatEvent::MessageCreated(message)
                if message.kind == MessageKind::Poke && message.content == note =>
            {
                Some(message.id.clone())
            }
            _ => None,
        })
        .await;
    if let Some(poke) = &seen {
        made.messages.push((dm.clone(), poke.clone()));
    }
    report.step(
        "poke, seen by account 2",
        match poked {
            Some(Ok(channel)) => check(channel == dm && seen.is_some(), "not seen in the DM"),
            Some(Err(error)) => Err(why(&error)),
            None => Err("no answer".into()),
        },
    );

    // Our status message and our About me.
    let status = format!("{tag}: status");
    b.forget();
    a.send(ChatCommand::SetPresence {
        status: None::<PresenceKind>,
        status_message: Some(Some(status.clone())),
        clear_after_secs: Some(600),
    });
    let seen = b
        .extra(&me, |it| {
            it.status_message.as_deref() == Some(status.as_str())
                && it.status_expires_at_ms.is_some()
        })
        .await;
    report.step(
        "set a status message, seen by account 2",
        check(seen.is_some(), "not seen"),
    );
    a.send(ChatCommand::SetPresence {
        status: None,
        status_message: Some(None),
        clear_after_secs: None,
    });
    let seen = b.extra(&me, |it| it.status_message.is_none()).await;
    report.step(
        "clear the status message, seen by account 2",
        check(seen.is_some(), "not seen"),
    );
    let about = format!("{tag}: about");
    a.send(ChatCommand::PatchSelf {
        nickname: None,
        about: Some(Some(about.clone())),
        avatar: None,
    });
    let seen = b
        .extra(&me, |it| it.about.as_deref() == Some(about.as_str()))
        .await;
    report.step(
        "change the About me, seen by account 2",
        check(seen.is_some(), "not seen"),
    );

    // Refused as it has to be: the current password is not this one. Should it be taken all the
    // same, the new one is the one the account has, so nothing would change.
    let current = std::env::var("PYLON_SMOKE_PASSWORD_1").unwrap_or_default();
    let req_id = a.request();
    a.send(ChatCommand::ChangePassword {
        req_id,
        current_password: Secret::new("not the password of this account".into()),
        new_password: Secret::new(current),
    });
    let changed = a
        .wait(|event| match event {
            ChatEvent::PasswordChanged {
                req_id: got,
                result,
            } if *got == req_id => Some(result.clone()),
            _ => None,
        })
        .await;
    report.step(
        "a password change with a wrong current password is refused",
        match changed {
            Some(Err(RequestError::Refused { status, code, .. })) => check(
                status == 403 && code == "invalid_password",
                format!("HTTP {status} {code}"),
            ),
            other => Err(format!("{other:?}")),
        },
    );
    report.step(
        "no request of the run was refused so far",
        match a.refused().await {
            Some(why) => Err(why),
            None => Ok(()),
        },
    );
}

/// Deletes what the run made, puts back what it changed, and looks that both are done.
async fn clean_up(
    report: &mut Report,
    made: &mut Made,
    a: &mut Client,
    b: &mut Client,
    ready: &Ready,
    scope: &Scope,
    run: u64,
) {
    let channel = id(CHANNEL);
    let me = id(ACCOUNTS[0].1);
    let tag = format!("chat smoke {run}");
    let dm = scope.dm.lock().unwrap().clone().map(|it| id(&it));
    let channels: Vec<Snowflake> = [Some(channel.clone()), dm].into_iter().flatten().collect();

    // One file by itself, so that deleting a file is asked for too.
    if let Some((file, url)) = made.files.last().cloned() {
        b.forget();
        let deleted = ChatCommand::DeleteFile {
            channel: channel.clone(),
            file_id: file.clone(),
        };
        let deleted = a.file_op(deleted, &file).await;
        let seen = b
            .wait(|event| match event {
                ChatEvent::MessageUpdated { message, .. }
                    if message.attachments.len() == 1
                        && message.attachments.iter().all(|it| it.id != file) =>
                {
                    Some(())
                }
                _ => None,
            })
            .await;
        report.step(
            "delete a file, seen by account 2",
            deleted.and_then(|()| check(seen.is_some(), "no update seen")),
        );
        report.step(
            "the deleted file is gone",
            match a.bytes(&url).await {
                Err(RequestError::Refused { status: 404, .. }) => Ok(()),
                Err(error) => Err(why(&error)),
                Ok(_) => Err("still there".into()),
            },
        );
    }

    b.forget();
    a.forget();
    // Anything of this run that was not noted, a send whose answer was lost for one.
    for channel in &channels {
        let page = a
            .page(|req_id| ChatCommand::LoadLatest {
                req_id,
                channel: channel.clone(),
            })
            .await;
        for message in page.map(|it| it.0).unwrap_or_default() {
            let noted = made.messages.iter().any(|it| it.1 == message.id);
            if !noted && message.author_id == me && message.content.starts_with(&tag) {
                made.messages.push((channel.clone(), message.id));
            }
        }
    }
    let mut gone = 0;
    let mut kept = Vec::new();
    for (channel, message) in made.messages.clone() {
        let req_id = a.request();
        a.send(ChatCommand::DeleteMessage {
            req_id,
            channel: channel.clone(),
            message: message.clone(),
        });
        let seen = b
            .wait(|event| match event {
                ChatEvent::MessageDeleted { message_id, .. } if *message_id == message => Some(()),
                _ => None,
            })
            .await;
        match seen {
            Some(()) => gone += 1,
            None => kept.push(message.to_string()),
        }
    }
    let refused = a.refused().await;
    report.step(
        &format!(
            "delete the run's {} messages, seen by account 2",
            made.messages.len()
        ),
        check(
            gone == made.messages.len() && refused.is_none(),
            format!("kept {kept:?}, refused {refused:?}"),
        ),
    );

    let mut left = Vec::new();
    for channel in &channels {
        match a
            .page(|req_id| ChatCommand::LoadLatest {
                req_id,
                channel: channel.clone(),
            })
            .await
        {
            Ok((page, ..)) => left.extend(
                page.iter()
                    .filter(|it| {
                        it.content.starts_with(&tag)
                            || made.messages.iter().any(|made| made.1 == it.id)
                    })
                    .map(|it| format!("message {}", it.id)),
            ),
            Err(error) => left.push(format!("could not look: {error}")),
        }
    }
    match a.files(&channel, "", FileFilter::All).await {
        Ok(files) => left.extend(
            files
                .iter()
                .filter(|it| made.files.iter().any(|made| made.0 == it.file.id))
                .map(|it| format!("file {}", it.file.id)),
        ),
        Err(error) => left.push(format!("could not look: {error}")),
    }
    for (file, url) in &made.files {
        if !matches!(
            a.bytes(url).await,
            Err(RequestError::Refused { status: 404, .. })
        ) {
            left.push(format!("the bytes of file {file}"));
        }
    }
    report.step(
        "nothing of the run is left: pages, file list, file urls",
        check(left.is_empty(), left.join(", ")),
    );

    // The message read up to before may have been deleted meanwhile; then it stays unread.
    if let Some(before) = made.read_before.clone() {
        a.forget();
        a.send(ChatCommand::AckRead {
            channel: channel.clone(),
            last_message_id: before.clone(),
        });
        let read = a
            .wait(|event| match event {
                ChatEvent::ReadStateUpdated {
                    channel: got,
                    last_acknowledged_message_id,
                } if *got == channel && *last_acknowledged_message_id == before => Some(()),
                _ => None,
            })
            .await;
        report.step(
            "put the read cursor back",
            check(read.is_some(), format!("could not go back to {before:?}")),
        );
    }
    if let (Some(status), Some(about)) = (made.status_before.clone(), made.about_before.clone()) {
        let had = ready.extras.get(&me).cloned().unwrap_or_default();
        a.send(ChatCommand::SetPresence {
            status: None,
            status_message: Some(status.clone()),
            clear_after_secs: None,
        });
        b.forget();
        a.send(ChatCommand::PatchSelf {
            nickname: None,
            about: Some(about.clone()),
            avatar: None,
        });
        let seen = b.extra(&me, |it| it.about == had.about).await;
        let refused = a.refused().await;
        report.step(
            "put the status message and the About me back",
            check(
                seen.is_some() && refused.is_none(),
                format!("About me seen {}, refused {refused:?}", seen.is_some()),
            ),
        );
    }
}
