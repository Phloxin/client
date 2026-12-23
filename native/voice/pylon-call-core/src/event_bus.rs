// Persistent `/ws?v=1` event bus outliving individual calls.
//
// Owns reconnect backoff, session resume (`op 1 Identify { resume: { session_id, seq } }`),
// authoritative resync on `resumed: false`, forced token refresh on `4002 AuthFailed` (up to
// `MAX_AUTH_RETRIES` consecutive tries), fatal stop on `4000 UpdateRequired` and `CloseAction::Stop`,
// and OS network offline/online + system sleep/wake transitions.

use std::{
    collections::HashMap,
    time::{Duration, Instant as StdInstant, SystemTime, UNIX_EPOCH},
};

use pylon_voice_signal::{
    CloseAction, CloseCode, Snowflake, Socket, StreamKey, classify_close,
    events::{
        self, CallRingEnded, Channel, Client, ClientBanned, ClientKicked, EventFrame, Identified,
        PresenceStatus, PresenceUpdate, Ready, ReadyRing, ReadyStream, StreamEnded, StreamStarted,
        StreamViewersUpdated, VoiceState, op,
    },
};
use tokio::sync::{
    mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    oneshot,
};
use tracing::{debug, info, warn};

use crate::{
    auth::{AccountSession, AuthError},
    events::{EventSocket, Received},
    net::{self, CLIENT_NAME},
};

/// Maximum consecutive `4002 AuthFailed` closes before declaring the session expired.
pub const MAX_AUTH_RETRIES: u32 = 2;

/// Default base delay for exponential reconnect backoff.
pub const RECONNECT_BASE_DELAY: Duration = Duration::from_secs(1);

/// Default ceiling for exponential reconnect backoff.
pub const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(30);

/// Wall-vs-monotonic clock drift threshold treated as a system sleep/wake event.
const SUSPEND_WALL_JUMP_MS: u64 = 5_000;
/// How often the clocks are compared while nothing else happens on the socket.
const SUSPEND_LOOK_EVERY: Duration = Duration::from_secs(2);

/// Configuration for `EventBus`, overridable in tests.
#[derive(Clone, Debug)]
pub struct BusConfig {
    pub ws_url: String,
    pub client_version: String,
    pub base_delay: Duration,
    pub max_delay: Duration,
    pub max_auth_retries: u32,
    pub ready_wait: Duration,
    pub close_wait: Duration,
}

impl BusConfig {
    pub fn for_host(host: &str) -> Self {
        Self {
            ws_url: events::event_socket_url(host),
            client_version: CLIENT_NAME.to_string(),
            base_delay: RECONNECT_BASE_DELAY,
            max_delay: RECONNECT_MAX_DELAY,
            max_auth_retries: MAX_AUTH_RETRIES,
            ready_wait: net::CONNECT_TIMEOUT,
            close_wait: Duration::from_secs(2),
        }
    }
}

/// Authoritative server state rebuilt from `Ready` and updated incrementally from dispatches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BusSnapshot {
    pub channels: HashMap<Snowflake, Channel>,
    pub clients: HashMap<Snowflake, Client>,
    pub presences: HashMap<Snowflake, PresenceStatus>,
    pub voice_states: HashMap<Snowflake, VoiceState>,
    pub streams: HashMap<StreamKey, ReadyStream>,
    pub rings: HashMap<Snowflake, ReadyRing>,
}

impl BusSnapshot {
    pub fn from_ready(ready: &Ready) -> Self {
        Self {
            channels: ready
                .channels
                .iter()
                .cloned()
                .map(|c| (c.id.clone(), c))
                .collect(),
            clients: ready
                .clients
                .iter()
                .cloned()
                .map(|c| (c.id.clone(), c))
                .collect(),
            presences: ready
                .presences
                .iter()
                .map(|p| (p.client_id.clone(), p.status))
                .collect(),
            voice_states: ready
                .voice_states
                .iter()
                .cloned()
                .map(|v| (v.client_id.clone(), v))
                .collect(),
            streams: ready
                .streams
                .iter()
                .cloned()
                .map(|s| (s.stream_key.clone(), s))
                .collect(),
            rings: ready
                .rings
                .iter()
                .cloned()
                .map(|r| (r.channel_id.clone(), r))
                .collect(),
        }
    }

    /// Applies an incremental `op 3` dispatch onto the snapshot.
    pub fn apply_dispatch(&mut self, event: &str, data: &serde_json::Value) {
        let _ = self.apply_dispatch_changed(event, data);
    }

    /// Applies an incremental `op 3` dispatch onto the snapshot and returns `true` when any
    /// directory-visible field (channels, clients, presences, voice states, streams) changed.
    pub(crate) fn apply_dispatch_changed(&mut self, event: &str, data: &serde_json::Value) -> bool {
        match event {
            "ChannelCreated" | "ChannelUpdated" => {
                if let Ok(ch) = serde_json::from_value::<Channel>(data.clone()) {
                    let prev = self.channels.insert(ch.id.clone(), ch.clone());
                    return prev.as_ref() != Some(&ch);
                }
            }
            "ChannelDeleted" => {
                if let Some(id) = data["id"].as_str().or_else(|| data.as_str())
                    && let Some(sf) = Snowflake::parse(id)
                {
                    let removed_ch = self.channels.remove(&sf).is_some();
                    self.rings.remove(&sf);
                    let streams_before = self.streams.len();
                    self.streams.retain(|_, s| s.channel_id != sf);
                    return removed_ch || self.streams.len() != streams_before;
                }
            }
            "NewUser" | "ClientModified" => {
                if let Ok(client) = serde_json::from_value::<Client>(data.clone()) {
                    let prev = self.clients.insert(client.id.clone(), client.clone());
                    return prev.as_ref() != Some(&client);
                }
            }
            "PresenceUpdate" => {
                if let Ok(update) = serde_json::from_value::<PresenceUpdate>(data.clone()) {
                    let prev = self.presences.insert(update.client_id, update.status);
                    return prev != Some(update.status);
                }
            }
            "ClientRemoved" => {
                if let Some(id) = data["id"].as_str()
                    && let Some(sf) = Snowflake::parse(id)
                {
                    let removed_client = self.clients.remove(&sf).is_some();
                    let removed_presence = self.presences.remove(&sf).is_some();
                    let removed_voice = self.voice_states.remove(&sf).is_some();
                    return removed_client || removed_presence || removed_voice;
                }
            }
            "ClientKicked" => {
                // Kicking disconnects the client without removing them from the server roster.
                if let Ok(kicked) = serde_json::from_value::<ClientKicked>(data.clone()) {
                    let id = kicked.client.id.clone();
                    let removed_voice = self.voice_states.remove(&id).is_some();
                    let prev_presence = self.presences.insert(id, PresenceStatus::Offline);
                    return removed_voice || prev_presence != Some(PresenceStatus::Offline);
                }
            }
            "ClientBanned" => {
                if let Ok(banned) = serde_json::from_value::<ClientBanned>(data.clone()) {
                    let id = banned.client.id;
                    let removed_client = self.clients.remove(&id).is_some();
                    let removed_presence = self.presences.remove(&id).is_some();
                    let removed_voice = self.voice_states.remove(&id).is_some();
                    return removed_client || removed_presence || removed_voice;
                }
            }
            "VoiceStateUpdate" => {
                if let Ok(vs) = serde_json::from_value::<VoiceState>(data.clone()) {
                    if vs.channel_id.is_some() {
                        let prev = self.voice_states.insert(vs.client_id.clone(), vs.clone());
                        return prev.as_ref() != Some(&vs);
                    }
                    return self.voice_states.remove(&vs.client_id).is_some();
                }
            }
            "StreamStarted" => {
                if let Ok(st) = serde_json::from_value::<StreamStarted>(data.clone()) {
                    let mut inserted = false;
                    self.streams
                        .entry(st.stream_key.clone())
                        .or_insert_with(|| {
                            inserted = true;
                            ReadyStream {
                                stream_key: st.stream_key,
                                owner: st.owner,
                                channel_id: st.channel_id,
                                viewers: Vec::new(),
                            }
                        });
                    return inserted;
                }
            }
            "StreamViewersUpdated" => {
                if let Ok(upd) = serde_json::from_value::<StreamViewersUpdated>(data.clone())
                    && let Some(stream) = self.streams.get_mut(&upd.stream_key)
                {
                    let before = stream.viewers.clone();
                    for add in upd.added {
                        if !stream.viewers.contains(&add) {
                            stream.viewers.push(add);
                        }
                    }
                    stream.viewers.retain(|v| !upd.removed.contains(v));
                    return stream.viewers != before;
                }
            }
            "StreamEnded" => {
                if let Ok(ended) = serde_json::from_value::<StreamEnded>(data.clone()) {
                    return self.streams.remove(&ended.stream_key).is_some();
                }
            }
            "CallRinging" => {
                if let Ok(ring) = serde_json::from_value::<ReadyRing>(data.clone()) {
                    self.rings.insert(ring.channel_id.clone(), ring);
                }
            }
            "CallRingEnded" => {
                if let Ok(ended) = serde_json::from_value::<CallRingEnded>(data.clone()) {
                    self.rings.remove(&ended.channel_id);
                }
            }
            _ => {}
        }
        false
    }
}

/// Events emitted by `EventBus` to the call session / controller.
#[derive(Debug, Clone)]
pub enum BusEvent {
    /// Handshake (`op 15 Identified`) succeeded.
    Connected {
        session_id: Snowflake,
        resumed: bool,
    },
    /// Authoritative `Ready` snapshot received after `resumed: false`.
    Ready {
        ready: Box<Ready>,
        was_resync: bool,
        snapshot: Box<BusSnapshot>,
    },
    /// Any non-Ready, non-Identified frame (`op 3` dispatch, `op 7`, `op 12`, `op 13`, `op 0`).
    Frame(EventFrame),
    /// Socket dropped and reconnect is scheduled.
    Reconnecting { attempt: u32, reason: String },
    /// Bus entered explicit offline state and closed its socket.
    Offline,
    /// Session expired (e.g. `4002` retries exhausted or refresh rejected).
    SessionExpired(String),
    /// Server closed with `4000 UpdateRequired` or refresh returned `426`.
    UpdateRequired(String),
    /// Server closed with a terminal code (`4004 Replaced`, `4006 Kicked`, `4007 Banned`).
    ClosedFatal { code: CloseCode, reason: String },
}

enum BusOrder {
    Send(String, oneshot::Sender<Result<(), String>>),
    Offline,
    Online,
    Wake,
    Close(Duration, oneshot::Sender<()>),
}

/// Handle to a running persistent `EventBus` background task.
pub struct EventBus {
    orders: UnboundedSender<BusOrder>,
    events: UnboundedReceiver<BusEvent>,
}

impl EventBus {
    /// Starts the persistent event bus task on the current Tokio runtime.
    pub fn start(tls: rustls::ClientConfig, session: AccountSession, config: BusConfig) -> Self {
        let (orders, orders_rx) = unbounded_channel();
        let (events_tx, events) = unbounded_channel();
        tokio::spawn(run_bus(tls, session, config, orders_rx, events_tx));
        Self { orders, events }
    }

    /// Sends a JSON frame on the currently open event socket.
    pub async fn send(&mut self, text: String) -> Result<(), String> {
        let (done, rx) = oneshot::channel();
        if self.orders.send(BusOrder::Send(text, done)).is_err() {
            return Err("event bus: stopped".into());
        }
        rx.await
            .unwrap_or_else(|_| Err("event bus: stopped".into()))
    }

    /// Receives the next `BusEvent`. Cancel-safe.
    pub async fn recv(&mut self) -> Option<BusEvent> {
        self.events.recv().await
    }

    /// Tells the bus the OS went offline: closes the current socket and pauses reconnects until
    /// `notify_online` or `notify_wake`.
    pub fn notify_offline(&self) {
        let _ = self.orders.send(BusOrder::Offline);
    }

    /// Tells the bus the OS came online: cancels backoff / offline pause and reconnects at once.
    pub fn notify_online(&self) {
        let _ = self.orders.send(BusOrder::Online);
    }

    /// Tells the bus the system woke from sleep: refreshes an expired token if needed, closes any
    /// stale socket, and reconnects/resumes immediately.
    pub fn notify_wake(&self) {
        let _ = self.orders.send(BusOrder::Wake);
    }

    /// Cleanly closes the event socket and stops the reconnect loop.
    pub async fn close(&mut self, wait: Duration) {
        let (done, rx) = oneshot::channel();
        if self.orders.send(BusOrder::Close(wait, done)).is_ok() {
            let _ = rx.await;
        }
    }
}

fn wall_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn backoff_delay(base: Duration, max: Duration, attempt: u32) -> Duration {
    let shift = attempt.min(16);
    let factor = 1u64 << shift;
    let raw_ms = (base.as_millis() as u64).saturating_mul(factor);
    let capped_ms = raw_ms.min(max.as_millis() as u64);
    // Deterministic-range jitter in [0.5, 1.0].
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos()) as f64;
    let frac = (nanos % 1000.0) / 1000.0;
    let jittered = ((capped_ms as f64) * (0.5 + 0.5 * frac)).round() as u64;
    Duration::from_millis(jittered.max(1))
}

struct BusState {
    session_id: Option<Snowflake>,
    last_seq: Option<u64>,
    had_session: bool,
    snapshot: BusSnapshot,
    reconnect_attempts: u32,
    auth_failures: u32,
    force_refresh: bool,
    offline: bool,
    last_wall_ms: u64,
    last_mono: StdInstant,
}

impl BusState {
    fn new() -> Self {
        Self {
            session_id: None,
            last_seq: None,
            had_session: false,
            snapshot: BusSnapshot::default(),
            reconnect_attempts: 0,
            auth_failures: 0,
            force_refresh: false,
            offline: false,
            last_wall_ms: wall_now_ms(),
            last_mono: StdInstant::now(),
        }
    }

    fn detect_suspend_jump(&mut self) -> bool {
        let now_wall = wall_now_ms();
        let now_mono = StdInstant::now();
        let d_wall = now_wall.saturating_sub(self.last_wall_ms);
        let d_mono = now_mono
            .saturating_duration_since(self.last_mono)
            .as_millis() as u64;
        self.last_wall_ms = now_wall;
        self.last_mono = now_mono;
        d_wall.saturating_sub(d_mono) >= SUSPEND_WALL_JUMP_MS
    }
}

enum LoopAction {
    ReconnectNow,
    ReconnectBackoff(String),
    WaitOffline,
    Stop,
}

async fn run_bus(
    tls: rustls::ClientConfig,
    session: AccountSession,
    config: BusConfig,
    mut orders: UnboundedReceiver<BusOrder>,
    events_tx: UnboundedSender<BusEvent>,
) {
    let mut state = BusState::new();

    loop {
        if state.offline {
            match wait_while_offline(&mut orders).await {
                OfflineWake::Online => {
                    state.offline = false;
                    state.reconnect_attempts = 0;
                }
                OfflineWake::Wake => {
                    state.offline = false;
                    state.reconnect_attempts = 0;
                }
                OfflineWake::Stop => return,
            }
        }

        // Obtain a fresh access token (forcing refresh after 4002 AuthFailed).
        let force = std::mem::take(&mut state.force_refresh);
        let token = match session.get_fresh_token(force).await {
            Ok(tok) => tok,
            Err(AuthError::SessionExpired(msg)) => {
                let _ = events_tx.send(BusEvent::SessionExpired(msg));
                return;
            }
            Err(AuthError::UpdateRequired(msg)) => {
                let _ = events_tx.send(BusEvent::UpdateRequired(msg));
                return;
            }
            Err(err) => {
                let reason = format!("token refresh failed: {err}");
                let delay = backoff_delay(
                    config.base_delay,
                    config.max_delay,
                    state.reconnect_attempts,
                );
                state.reconnect_attempts = state.reconnect_attempts.saturating_add(1);
                let _ = events_tx.send(BusEvent::Reconnecting {
                    attempt: state.reconnect_attempts,
                    reason,
                });
                match sleep_backoff(&mut orders, delay).await {
                    BackoffWake::Elapsed | BackoffWake::Online | BackoffWake::Wake => continue,
                    BackoffWake::Offline => {
                        state.offline = true;
                        let _ = events_tx.send(BusEvent::Offline);
                        continue;
                    }
                    BackoffWake::Stop => return,
                }
            }
        };

        // Dial /ws?v=1, interruptible by Offline/Online/Wake/Close orders.
        let socket = match dial_interruptible(&tls, &config.ws_url, &mut orders).await {
            DialOutcome::Connected(ws) => *ws,
            DialOutcome::Failed(reason) => {
                let delay = backoff_delay(
                    config.base_delay,
                    config.max_delay,
                    state.reconnect_attempts,
                );
                state.reconnect_attempts = state.reconnect_attempts.saturating_add(1);
                let _ = events_tx.send(BusEvent::Reconnecting {
                    attempt: state.reconnect_attempts,
                    reason,
                });
                match sleep_backoff(&mut orders, delay).await {
                    BackoffWake::Elapsed | BackoffWake::Online | BackoffWake::Wake => continue,
                    BackoffWake::Offline => {
                        state.offline = true;
                        let _ = events_tx.send(BusEvent::Offline);
                        continue;
                    }
                    BackoffWake::Stop => return,
                }
            }
            DialOutcome::Offline => {
                state.offline = true;
                let _ = events_tx.send(BusEvent::Offline);
                continue;
            }
            DialOutcome::Online | DialOutcome::Wake => {
                state.reconnect_attempts = 0;
                continue;
            }
            DialOutcome::Stop => return,
        };

        let mut ev_sock = EventSocket::start(socket);
        // Replay starts at the requested cursor, so ask for the sequence after the last received.
        let resume = state
            .session_id
            .as_ref()
            .zip(state.last_seq.map(|seq| seq + 1));
        let identify = events::identify_with_resume(&token, Some(&config.client_version), resume);
        if let Err(err) = ev_sock.send(identify).await {
            let delay = backoff_delay(
                config.base_delay,
                config.max_delay,
                state.reconnect_attempts,
            );
            state.reconnect_attempts = state.reconnect_attempts.saturating_add(1);
            let _ = events_tx.send(BusEvent::Reconnecting {
                attempt: state.reconnect_attempts,
                reason: format!("identify send failed: {err}"),
            });
            match sleep_backoff(&mut orders, delay).await {
                BackoffWake::Elapsed | BackoffWake::Online | BackoffWake::Wake => continue,
                BackoffWake::Offline => {
                    state.offline = true;
                    let _ = events_tx.send(BusEvent::Offline);
                    continue;
                }
                BackoffWake::Stop => return,
            }
        }

        let action =
            drive_connected(&mut ev_sock, &mut state, &config, &mut orders, &events_tx).await;
        match action {
            LoopAction::Stop => return,
            LoopAction::WaitOffline => {
                state.offline = true;
                let _ = events_tx.send(BusEvent::Offline);
            }
            LoopAction::ReconnectNow => {
                state.reconnect_attempts = 0;
            }
            LoopAction::ReconnectBackoff(reason) => {
                let delay = backoff_delay(
                    config.base_delay,
                    config.max_delay,
                    state.reconnect_attempts,
                );
                state.reconnect_attempts = state.reconnect_attempts.saturating_add(1);
                let _ = events_tx.send(BusEvent::Reconnecting {
                    attempt: state.reconnect_attempts,
                    reason,
                });
                match sleep_backoff(&mut orders, delay).await {
                    BackoffWake::Elapsed | BackoffWake::Online | BackoffWake::Wake => {}
                    BackoffWake::Offline => {
                        state.offline = true;
                        let _ = events_tx.send(BusEvent::Offline);
                    }
                    BackoffWake::Stop => return,
                }
            }
        }
    }
}

async fn drive_connected(
    ev_sock: &mut EventSocket,
    state: &mut BusState,
    config: &BusConfig,
    orders: &mut UnboundedReceiver<BusOrder>,
    events_tx: &UnboundedSender<BusEvent>,
) -> LoopAction {
    let mut identified = false;
    let mut awaiting_ready = false;
    let mut was_resync = false;
    let handshake_deadline = tokio::time::Instant::now() + config.ready_wait;

    loop {
        if state.detect_suspend_jump() {
            warn!("event bus detected system suspend/wake jump; reconnecting");
            ev_sock.close(Duration::ZERO).await;
            return LoopAction::ReconnectNow;
        }

        let handshake_sleep = async {
            if !identified || awaiting_ready {
                tokio::time::sleep_until(handshake_deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            biased;
            order = orders.recv() => match order {
                None => {
                    ev_sock.close(config.close_wait).await;
                    return LoopAction::Stop;
                }
                Some(BusOrder::Close(wait, done)) => {
                    ev_sock.close(wait).await;
                    let _ = done.send(());
                    return LoopAction::Stop;
                }
                Some(BusOrder::Offline) => {
                    info!("event bus going offline: closing socket");
                    ev_sock.close(Duration::ZERO).await;
                    return LoopAction::WaitOffline;
                }
                Some(BusOrder::Online) => {
                    debug!("event bus online signal while connected");
                }
                Some(BusOrder::Wake) => {
                    info!("event bus wake signal: reconnecting stale socket");
                    ev_sock.close(Duration::ZERO).await;
                    return LoopAction::ReconnectNow;
                }
                Some(BusOrder::Send(text, done)) => {
                    let res = ev_sock.send(text).await;
                    let _ = done.send(res);
                }
            },
            () = tokio::time::sleep(SUSPEND_LOOK_EVERY) => {}
            () = handshake_sleep => {
                warn!("event socket handshake/Ready timed out");
                ev_sock.close(Duration::ZERO).await;
                return LoopAction::ReconnectBackoff("event socket handshake timed out".into());
            }
            received = ev_sock.receive() => match received {
                Received::Frame(frame) => {
                    if frame.op == op::IDENTIFIED {
                        let Ok(id) = serde_json::from_value::<Identified>(frame.data.clone()) else {
                            warn!("event socket op 15 did not parse");
                            ev_sock.close(Duration::ZERO).await;
                            return LoopAction::ReconnectBackoff("op 15 parse error".into());
                        };
                        identified = true;
                        state.reconnect_attempts = 0;
                        state.auth_failures = 0;
                        if id.resumed {
                            state.session_id = Some(id.session_id.clone());
                            awaiting_ready = false;
                            was_resync = false;
                            info!(session = %id.session_id, last_seq = ?state.last_seq, "event bus resumed");
                        } else {
                            was_resync = state.had_session;
                            state.session_id = Some(id.session_id.clone());
                            state.last_seq = None;
                            awaiting_ready = true;
                            info!(session = %id.session_id, was_resync, "event bus fresh session");
                        }
                        state.had_session = true;
                        if events_tx.send(BusEvent::Connected {
                            session_id: id.session_id,
                            resumed: id.resumed,
                        }).is_err() {
                            return LoopAction::Stop;
                        }
                        continue;
                    }

                    if frame.op == op::DISPATCH {
                        if let Some(seq) = frame.seq {
                            state.last_seq = Some(seq);
                        }
                        if frame.event.as_deref() == Some("Ready") {
                            match serde_json::from_value::<Ready>(frame.data.clone()) {
                                Ok(ready) => {
                                    awaiting_ready = false;
                                    state.snapshot = BusSnapshot::from_ready(&ready);
                                    if events_tx.send(BusEvent::Ready {
                                        ready: Box::new(ready),
                                        was_resync,
                                        snapshot: Box::new(state.snapshot.clone()),
                                    }).is_err() {
                                        return LoopAction::Stop;
                                    }
                                    continue;
                                }
                                Err(err) => {
                                    warn!("Ready dispatch parse failed: {err}");
                                    ev_sock.close(Duration::ZERO).await;
                                    return LoopAction::ReconnectBackoff(format!("Ready parse: {err}"));
                                }
                            }
                        }
                        if let Some(ev_name) = frame.event.as_deref() {
                            state.snapshot.apply_dispatch(ev_name, &frame.data);
                        }
                    }

                    if events_tx.send(BusEvent::Frame(frame)).is_err() {
                        return LoopAction::Stop;
                    }
                }
                Received::Closed(close) => {
                    return handle_close(close, state, config, events_tx);
                }
                Received::Failed(err) => {
                    return LoopAction::ReconnectBackoff(err);
                }
            }
        }
    }
}

fn handle_close(
    close: Option<(u16, String)>,
    state: &mut BusState,
    config: &BusConfig,
    events_tx: &UnboundedSender<BusEvent>,
) -> LoopAction {
    let code = close.as_ref().map(|(c, _)| *c);
    let class = classify_close(Socket::Events, code);
    let reason = match &close {
        Some((c, r)) if !r.is_empty() => format!("{c} {r} ({})", class.reason),
        Some((c, _)) => format!("{c} ({})", class.reason),
        None => "connection lost".into(),
    };
    match class.action {
        CloseAction::Update => {
            let _ = events_tx.send(BusEvent::UpdateRequired(reason));
            LoopAction::Stop
        }
        CloseAction::Stop => {
            let cc = class.code.unwrap_or(CloseCode::Replaced);
            let _ = events_tx.send(BusEvent::ClosedFatal { code: cc, reason });
            LoopAction::Stop
        }
        CloseAction::Reauth => {
            state.auth_failures += 1;
            if state.auth_failures > config.max_auth_retries {
                let _ = events_tx.send(BusEvent::SessionExpired(format!(
                    "event socket rejected authentication {} times ({reason})",
                    state.auth_failures
                )));
                return LoopAction::Stop;
            }
            state.force_refresh = true;
            info!(
                attempt = state.auth_failures,
                "event socket 4002 AuthFailed; forcing token refresh"
            );
            LoopAction::ReconnectNow
        }
        CloseAction::Fresh => {
            state.session_id = None;
            state.last_seq = None;
            LoopAction::ReconnectBackoff(reason)
        }
        CloseAction::Resume | CloseAction::IfInVoice => LoopAction::ReconnectBackoff(reason),
    }
}

enum OfflineWake {
    Online,
    Wake,
    Stop,
}

async fn wait_while_offline(orders: &mut UnboundedReceiver<BusOrder>) -> OfflineWake {
    while let Some(order) = orders.recv().await {
        match order {
            BusOrder::Online => return OfflineWake::Online,
            BusOrder::Wake => return OfflineWake::Wake,
            BusOrder::Offline => {}
            BusOrder::Send(_, done) => {
                let _ = done.send(Err("event bus: offline".into()));
            }
            BusOrder::Close(_, done) => {
                let _ = done.send(());
                return OfflineWake::Stop;
            }
        }
    }
    OfflineWake::Stop
}

enum BackoffWake {
    Elapsed,
    Online,
    Wake,
    Offline,
    Stop,
}

async fn sleep_backoff(orders: &mut UnboundedReceiver<BusOrder>, delay: Duration) -> BackoffWake {
    let deadline = tokio::time::Instant::now() + delay;
    loop {
        tokio::select! {
            biased;
            order = orders.recv() => match order {
                None => return BackoffWake::Stop,
                Some(BusOrder::Close(_, done)) => {
                    let _ = done.send(());
                    return BackoffWake::Stop;
                }
                Some(BusOrder::Online) => return BackoffWake::Online,
                Some(BusOrder::Wake) => return BackoffWake::Wake,
                Some(BusOrder::Offline) => return BackoffWake::Offline,
                Some(BusOrder::Send(_, done)) => {
                    let _ = done.send(Err("event bus: reconnecting".into()));
                }
            },
            () = tokio::time::sleep_until(deadline) => return BackoffWake::Elapsed,
        }
    }
}

enum DialOutcome {
    Connected(Box<net::Ws>),
    Failed(String),
    Offline,
    Online,
    Wake,
    Stop,
}

async fn dial_interruptible(
    tls: &rustls::ClientConfig,
    url: &str,
    orders: &mut UnboundedReceiver<BusOrder>,
) -> DialOutcome {
    let dial = net::connect(tls, url);
    tokio::pin!(dial);
    loop {
        tokio::select! {
            biased;
            order = orders.recv() => match order {
                None => return DialOutcome::Stop,
                Some(BusOrder::Close(_, done)) => {
                    let _ = done.send(());
                    return DialOutcome::Stop;
                }
                Some(BusOrder::Offline) => return DialOutcome::Offline,
                Some(BusOrder::Online) => return DialOutcome::Online,
                Some(BusOrder::Wake) => return DialOutcome::Wake,
                Some(BusOrder::Send(_, done)) => {
                    let _ = done.send(Err("event bus: connecting".into()));
                }
            },
            res = &mut dial => match res {
                Ok(ws) => return DialOutcome::Connected(Box::new(ws)),
                Err(err) => return DialOutcome::Failed(err),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::{
        MaybeTlsStream, accept_async,
        tungstenite::{
            Message,
            protocol::{CloseFrame, frame::coding::CloseCode as WsCloseCode},
        },
    };

    use super::*;
    use crate::auth::AuthTiming;

    fn close_msg(code: u16, reason: &str) -> Message {
        Message::Close(Some(CloseFrame {
            code: WsCloseCode::from(code),
            reason: reason.into(),
        }))
    }

    /// The bus's next event. A bus that says nothing more fails the test and does not hang it.
    async fn next(bus: &mut EventBus) -> Option<BusEvent> {
        tokio::time::timeout(Duration::from_secs(10), bus.recv())
            .await
            .expect("the event bus said nothing for 10 s")
    }

    fn fast_config(ws_url: String) -> BusConfig {
        BusConfig {
            ws_url,
            client_version: "test/1".into(),
            base_delay: Duration::from_millis(20),
            max_delay: Duration::from_millis(80),
            max_auth_retries: MAX_AUTH_RETRIES,
            ready_wait: Duration::from_secs(3),
            close_wait: Duration::from_millis(200),
        }
    }

    async fn spawn_refresh_http(next_token: &'static str) -> (String, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let count_c = Arc::clone(&count);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let count_c = Arc::clone(&count_c);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    let n = count_c.fetch_add(1, Ordering::SeqCst);
                    let now = wall_now_ms();
                    let body = json!({
                        "access_token": format!("{next_token}-{n}"),
                        "access_expires_at": now + 900_000,
                        "refresh_token": format!("rt-next-{n}"),
                        "refresh_expires_at": now + 86_400_000,
                        "server_time": now
                    })
                    .to_string();
                    let raw = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(raw.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), count)
    }

    #[tokio::test]
    async fn resume_and_resumed_false_resync_rebuild_authoritative_state() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_identifies = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let seen_c = Arc::clone(&seen_identifies);

        tokio::spawn(async move {
            // Connection 1: fresh session -> Ready -> dispatch seq=1,2 -> drop.
            let (s1, _) = listener.accept().await.unwrap();
            let mut ws1 = accept_async(MaybeTlsStream::Plain(s1)).await.unwrap();
            if let Some(Ok(Message::Text(t))) = ws1.next().await {
                seen_c
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(&t).unwrap());
            }
            ws1.send(Message::text(
                json!({ "op": op::IDENTIFIED, "data": { "session_id": "1001", "resumed": false, "heartbeat_interval_ms": 10_000 } }).to_string()
            )).await.unwrap();
            ws1.send(Message::text(
                json!({
                    "op": op::DISPATCH, "seq": 1, "event": "Ready",
                    "data": {
                        "clients": [{ "id": "1", "name": "alice" }],
                        "voice_states": [],
                        "channels": [{ "id": "10", "name": "Lobby", "type": "voice" }],
                        "streams": [],
                        "rings": []
                    }
                })
                .to_string(),
            ))
            .await
            .unwrap();
            ws1.send(Message::text(
                json!({
                    "op": op::DISPATCH, "seq": 2, "event": "StreamStarted",
                    "data": { "stream_key": "k1", "owner": "1", "channel_id": "10" }
                })
                .to_string(),
            ))
            .await
            .unwrap();
            // Drop without close frame.
            drop(ws1);

            // Connection 2: server accepts resume (resumed: true) and replays seq=3, then drops.
            let (s2, _) = listener.accept().await.unwrap();
            let mut ws2 = accept_async(MaybeTlsStream::Plain(s2)).await.unwrap();
            if let Some(Ok(Message::Text(t))) = ws2.next().await {
                seen_c
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(&t).unwrap());
            }
            ws2.send(Message::text(
                json!({ "op": op::IDENTIFIED, "data": { "session_id": "1001", "resumed": true, "heartbeat_interval_ms": 10_000 } }).to_string()
            )).await.unwrap();
            ws2.send(Message::text(
                json!({
                    "op": op::DISPATCH, "seq": 3, "event": "CallRinging",
                    "data": { "channel_id": "99", "caller_id": "1", "deadline": 123456 }
                })
                .to_string(),
            ))
            .await
            .unwrap();
            drop(ws2);

            // Connection 3: server refuses resume (resumed: false) and sends fresh Ready replacing state.
            let (s3, _) = listener.accept().await.unwrap();
            let mut ws3 = accept_async(MaybeTlsStream::Plain(s3)).await.unwrap();
            if let Some(Ok(Message::Text(t))) = ws3.next().await {
                seen_c
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(&t).unwrap());
            }
            ws3.send(Message::text(
                json!({ "op": op::IDENTIFIED, "data": { "session_id": "1002", "resumed": false, "heartbeat_interval_ms": 10_000 } }).to_string()
            )).await.unwrap();
            ws3.send(Message::text(
                json!({
                    "op": op::DISPATCH, "seq": 1, "event": "Ready",
                    "data": {
                        "clients": [{ "id": "1", "name": "alice" }, { "id": "2", "name": "bob" }],
                        "voice_states": [{ "client_id": "2", "channel_id": "20", "self_mute": false, "self_deaf": false, "server_mute": false, "server_deaf": false, "connected": true }],
                        "channels": [{ "id": "20", "name": "Room 2", "type": "voice" }, { "id": "30", "name": "dm", "type": "dm" }],
                        "streams": [{ "stream_key": "k2", "owner": "2", "channel_id": "20", "viewers": [] }],
                        "rings": []
                    }
                }).to_string()
            )).await.unwrap();
            let _ = ws3.next().await;
        });

        let tls = net::tls_config();
        let session = AccountSession::seeded_for_test(
            &tls,
            "http://127.0.0.1:1".into(),
            "at-1".into(),
            Some(wall_now_ms() + 900_000),
            Some("rt-1".into()),
            Some(wall_now_ms()),
            AuthTiming::default(),
        );
        let mut bus = EventBus::start(tls, session, fast_config(format!("ws://{addr}/ws?v=1")));

        // 1. Fresh connect + Ready.
        assert!(matches!(
            next(&mut bus).await,
            Some(BusEvent::Connected { resumed: false, .. })
        ));
        assert!(matches!(
            next(&mut bus).await,
            Some(BusEvent::Ready {
                was_resync: false,
                ..
            })
        ));
        assert!(
            matches!(next(&mut bus).await, Some(BusEvent::Frame(f)) if f.event.as_deref() == Some("StreamStarted"))
        );

        // 2. Drop + resumed: true + replayed CallRinging.
        let mut got_resumed = false;
        let mut got_resync = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_secs(2), bus.recv())
                .await
                .unwrap()
            {
                Some(BusEvent::Connected { resumed: true, .. }) => got_resumed = true,
                Some(BusEvent::Ready {
                    was_resync: true,
                    snapshot,
                    ..
                }) => {
                    got_resync = Some(*snapshot);
                    break;
                }
                _ => {}
            }
        }
        assert!(got_resumed, "expected resumed: true on reconnect 1");
        let snap = got_resync.expect("expected resumed: false Ready resync on reconnect 2");
        assert!(snap.channels.contains_key(&Snowflake::from(20u64)));
        assert!(snap.channels.contains_key(&Snowflake::from(30u64)));
        assert!(!snap.channels.contains_key(&Snowflake::from(10u64)));
        let k2: StreamKey = serde_json::from_value(json!("k2")).unwrap();
        let k1: StreamKey = serde_json::from_value(json!("k1")).unwrap();
        assert!(snap.streams.contains_key(&k2));
        assert!(!snap.streams.contains_key(&k1));
        assert!(snap.rings.is_empty());

        let ids = seen_identifies.lock().unwrap().clone();
        assert_eq!(ids.len(), 3);
        assert!(ids[0]["data"].get("resume").is_none());
        assert_eq!(ids[1]["data"]["resume"]["session_id"], "1001");
        assert_eq!(ids[1]["data"]["resume"]["seq"], 3);
        assert_eq!(ids[2]["data"]["resume"]["session_id"], "1001");
        assert_eq!(ids[2]["data"]["resume"]["seq"], 4);

        bus.close(Duration::from_millis(100)).await;
    }

    #[tokio::test]
    async fn close_4002_forces_refresh_up_to_two_tries_and_4000_stops_for_update() {
        let (http_base, refresh_calls) = spawn_refresh_http("at-refreshed").await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            // Always close with 4002 AuthFailed.
            for _ in 0..4 {
                let Ok((s, _)) = listener.accept().await else {
                    break;
                };
                let mut ws = accept_async(MaybeTlsStream::Plain(s)).await.unwrap();
                let _ = ws.next().await;
                let _ = ws.send(close_msg(4002, "bad token")).await;
            }
        });

        let tls = net::tls_config();
        let session = AccountSession::seeded_for_test(
            &tls,
            http_base,
            "at-stale".into(),
            Some(wall_now_ms() + 900_000),
            Some("rt-1".into()),
            Some(wall_now_ms()),
            AuthTiming::default(),
        );
        let mut bus = EventBus::start(
            tls.clone(),
            session.clone(),
            fast_config(format!("ws://{addr}/ws?v=1")),
        );
        let mut expired = false;
        while let Some(ev) = tokio::time::timeout(Duration::from_secs(3), bus.recv())
            .await
            .unwrap()
        {
            if matches!(ev, BusEvent::SessionExpired(_)) {
                expired = true;
                break;
            }
        }
        assert!(expired);
        // 1st 4002 -> refresh #1; 2nd 4002 -> refresh #2; 3rd 4002 -> SessionExpired.
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 2);

        // Now verify 4000 UpdateRequired stops immediately without reconnecting.
        let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a2 = l2.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_c = Arc::clone(&accepts);
        tokio::spawn(async move {
            while let Ok((s, _)) = l2.accept().await {
                accepts_c.fetch_add(1, Ordering::SeqCst);
                let mut ws = accept_async(MaybeTlsStream::Plain(s)).await.unwrap();
                let _ = ws.next().await;
                let _ = ws.send(close_msg(4000, "old version")).await;
            }
        });
        let mut bus2 = EventBus::start(tls, session, fast_config(format!("ws://{a2}/ws?v=1")));
        let ev = tokio::time::timeout(Duration::from_secs(2), bus2.recv())
            .await
            .unwrap();
        assert!(matches!(ev, Some(BusEvent::UpdateRequired(_))));
        assert_eq!(accepts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn offline_online_and_sleep_wake_drive_immediate_reconnect_and_token_refresh() {
        let (http_base, refresh_calls) = spawn_refresh_http("at-woke").await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tokens_seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let tokens_c = Arc::clone(&tokens_seen);

        tokio::spawn(async move {
            for idx in 0..3 {
                let Ok((s, _)) = listener.accept().await else {
                    break;
                };
                let mut ws = accept_async(MaybeTlsStream::Plain(s)).await.unwrap();
                if let Some(Ok(Message::Text(t))) = ws.next().await {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                    tokens_c
                        .lock()
                        .unwrap()
                        .push(v["data"]["token"].as_str().unwrap_or("").to_string());
                }
                let resumed = idx > 0;
                ws.send(Message::text(
                    json!({ "op": op::IDENTIFIED, "data": { "session_id": "2001", "resumed": resumed, "heartbeat_interval_ms": 10_000 } }).to_string()
                )).await.unwrap();
                if !resumed {
                    ws.send(Message::text(
                        json!({
                            "op": op::DISPATCH, "seq": 1, "event": "Ready",
                            "data": { "clients": [], "voice_states": [], "channels": [] }
                        })
                        .to_string(),
                    ))
                    .await
                    .unwrap();
                }
                // Keep socket open until client closes it.
                while let Some(Ok(msg)) = ws.next().await {
                    if matches!(msg, Message::Close(_)) {
                        break;
                    }
                }
            }
        });

        let tls = net::tls_config();
        let timing = AuthTiming {
            refresh_early: Duration::from_secs(90),
            min_refresh_interval: Duration::from_millis(10),
            retry_delay: Duration::from_millis(50),
            request_timeout: Duration::from_secs(5),
        };
        // Seed access token already near expiry so wake triggers a refresh before reconnect.
        let session = AccountSession::seeded_for_test(
            &tls,
            http_base,
            "at-initial".into(),
            Some(wall_now_ms() + 1_000),
            Some("rt-initial".into()),
            Some(wall_now_ms()),
            timing,
        );
        let mut cfg = fast_config(format!("ws://{addr}/ws?v=1"));
        // Long backoff to prove notify_online reconnects immediately rather than waiting.
        cfg.base_delay = Duration::from_secs(60);
        cfg.max_delay = Duration::from_secs(60);

        let mut bus = EventBus::start(tls, session, cfg);
        assert!(matches!(
            next(&mut bus).await,
            Some(BusEvent::Connected { resumed: false, .. })
        ));
        assert!(matches!(next(&mut bus).await, Some(BusEvent::Ready { .. })));

        // Go offline -> emits Offline and stays disconnected until Online.
        bus.notify_offline();
        assert!(matches!(next(&mut bus).await, Some(BusEvent::Offline)));
        assert!(
            tokio::time::timeout(Duration::from_millis(80), bus.recv())
                .await
                .is_err()
        );

        // Come online -> reconnects immediately (well under 60 s backoff) and refreshes expired token.
        tokio::time::sleep(Duration::from_millis(20)).await;
        bus.notify_online();
        let ev = tokio::time::timeout(Duration::from_secs(2), bus.recv())
            .await
            .unwrap();
        assert!(matches!(
            ev,
            Some(BusEvent::Connected { resumed: true, .. })
        ));
        assert!(refresh_calls.load(Ordering::SeqCst) >= 1);

        // Wake from sleep -> closes stale socket and reconnects immediately.
        bus.notify_wake();
        let ev2 = tokio::time::timeout(Duration::from_secs(2), bus.recv())
            .await
            .unwrap();
        assert!(matches!(
            ev2,
            Some(BusEvent::Connected { resumed: true, .. })
        ));
        let toks = tokens_seen.lock().unwrap().clone();
        assert_eq!(toks.len(), 3);
        assert!(
            toks.iter().any(|t| t.starts_with("at-woke-")),
            "expected refreshed token on reconnect/wake, got {toks:?}"
        );
        bus.close(Duration::from_millis(100)).await;
    }

    #[test]
    fn a_sleep_of_an_hour_is_seen_whatever_the_bus_did_before_it() {
        let seen: Vec<(u64, bool)> = [0, 1, 3, 10, 60]
            .map(|quiet| {
                let mut state = BusState::new();
                let q = Duration::from_secs(quiet);
                state.last_mono = StdInstant::now().checked_sub(q).unwrap();
                state.last_wall_ms = wall_now_ms() - 3_600_000 - q.as_millis() as u64;
                (quiet, state.detect_suspend_jump())
            })
            .into();
        assert!(
            seen.iter().all(|(_, detected)| *detected),
            "(quiet seconds before sleep, detected): {seen:?}"
        );
    }

    #[tokio::test]
    async fn resume_requests_replay_starting_at_next_seq_after_last_received() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let resume_seq = Arc::new(Mutex::new(None::<u64>));
        let resume_seq_c = Arc::clone(&resume_seq);

        tokio::spawn(async move {
            let (s1, _) = listener.accept().await.unwrap();
            let mut ws1 = accept_async(MaybeTlsStream::Plain(s1)).await.unwrap();
            let _ = ws1.next().await;
            ws1.send(Message::text(
                json!({ "op": op::IDENTIFIED, "data": { "session_id": "4001", "resumed": false, "heartbeat_interval_ms": 10_000 } }).to_string(),
            ))
            .await
            .unwrap();
            ws1.send(Message::text(
                json!({
                    "op": op::DISPATCH, "seq": 1, "event": "Ready",
                    "data": { "clients": [], "voice_states": [], "channels": [] }
                })
                .to_string(),
            ))
            .await
            .unwrap();
            ws1.send(Message::text(
                json!({
                    "op": op::DISPATCH, "seq": 2, "event": "StreamStarted",
                    "data": { "stream_key": "k1", "owner": "1", "channel_id": "10" }
                })
                .to_string(),
            ))
            .await
            .unwrap();
            drop(ws1);

            let (s2, _) = listener.accept().await.unwrap();
            let mut ws2 = accept_async(MaybeTlsStream::Plain(s2)).await.unwrap();
            if let Some(Ok(Message::Text(t))) = ws2.next().await {
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                *resume_seq_c.lock().unwrap() = v["data"]["resume"]["seq"].as_u64();
            }
            ws2.send(Message::text(
                json!({ "op": op::IDENTIFIED, "data": { "session_id": "4001", "resumed": true, "heartbeat_interval_ms": 10_000 } }).to_string(),
            ))
            .await
            .unwrap();
            let _ = ws2.next().await;
        });

        let tls = net::tls_config();
        let session = AccountSession::seeded_for_test(
            &tls,
            "http://127.0.0.1:1".into(),
            "at-1".into(),
            Some(wall_now_ms() + 900_000),
            Some("rt-1".into()),
            Some(wall_now_ms()),
            AuthTiming::default(),
        );
        let mut bus = EventBus::start(tls, session, fast_config(format!("ws://{addr}/ws?v=1")));
        assert!(matches!(
            next(&mut bus).await,
            Some(BusEvent::Connected { resumed: false, .. })
        ));
        assert!(matches!(next(&mut bus).await, Some(BusEvent::Ready { .. })));
        assert!(matches!(next(&mut bus).await, Some(BusEvent::Frame(_))));
        loop {
            if matches!(
                next(&mut bus).await,
                Some(BusEvent::Connected { resumed: true, .. })
            ) {
                break;
            }
        }
        assert_eq!(*resume_seq.lock().unwrap(), Some(3));
        bus.close(Duration::from_millis(100)).await;
    }

    #[test]
    fn client_banned_and_kicked_update_bus_snapshot() {
        let ready: Ready = serde_json::from_value(json!({
            "clients": [
                { "id": "1", "name": "alice" },
                { "id": "2", "name": "bob" }
            ],
            "voice_states": [
                { "client_id": "1", "channel_id": "10", "self_mute": false, "self_deaf": false, "server_mute": false, "server_deaf": false, "connected": true },
                { "client_id": "2", "channel_id": "10", "self_mute": false, "self_deaf": false, "server_mute": false, "server_deaf": false, "connected": true }
            ],
            "channels": [{ "id": "10", "name": "Lobby", "type": "voice" }]
        }))
        .unwrap();
        let mut snap = BusSnapshot::from_ready(&ready);
        let alice = Snowflake::parse("1").unwrap();
        let bob = Snowflake::parse("2").unwrap();

        snap.apply_dispatch(
            "ClientKicked",
            &json!({ "client": { "id": "1", "name": "alice" }, "reason": "bye" }),
        );
        assert!(snap.clients.contains_key(&alice));
        assert!(!snap.voice_states.contains_key(&alice));

        snap.apply_dispatch(
            "ClientBanned",
            &json!({ "client": { "id": "2", "name": "bob" }, "expires_at": null, "reason": "spam" }),
        );
        assert!(!snap.clients.contains_key(&bob));
        assert!(!snap.voice_states.contains_key(&bob));
    }
}
