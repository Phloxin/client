// Wayland GlobalShortcuts portal backend on a dedicated D-Bus session connection.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{Read, Write},
    os::unix::net::UnixStream,
    pin::Pin,
    str::FromStr,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ashpd::{
    AppID, Error as AshpdError, PortalError, WindowIdentifier,
    desktop::{
        CreateSessionOptions, ResponseError, Session,
        global_shortcuts::{
            Activated, BindShortcutsOptions, Deactivated, GlobalShortcuts, NewShortcut,
            ShortcutsChanged,
        },
    },
    register_host_app_with_connection,
    zbus::{
        self, Connection, Message,
        fdo::{DBusProxy, NameOwnerChanged},
        proxy::SignalStream,
    },
};
use async_io::Async;
use futures_lite::{Stream, StreamExt, future};
use pylon_call_api::{KeyAction, KeyEvent, KeySettings, KeyStatus, StoredInputMode};

use crate::{
    ParentWindow,
    matcher::{SlotAssignment, resolve_assignments},
    xdg_trigger::{is_wayland_portal_supported, to_xdg_trigger},
};

/// Minimum interval between repeated `Activated` signals without an intervening `Deactivated`
/// before a flip action triggers again.
pub const PORTAL_ANTI_REPEAT_WINDOW: Duration = Duration::from_secs(1);

const UNSUPPORTED_WAYLAND_MSG: &str = "Not supported on Wayland global shortcuts";
const PORTAL_BUS_NAME: &str = "org.freedesktop.portal.Desktop";

fn action_id(action: KeyAction) -> &'static str {
    match action {
        KeyAction::Mute => "mute",
        KeyAction::Deafen => "deafen",
        KeyAction::Talk => "talk",
    }
}

fn action_from_id(id: &str) -> Option<KeyAction> {
    match id {
        "mute" => Some(KeyAction::Mute),
        "deafen" => Some(KeyAction::Deafen),
        "talk" => Some(KeyAction::Talk),
        _ => None,
    }
}

fn action_description(action: KeyAction) -> &'static str {
    match action {
        KeyAction::Mute => "Toggle microphone mute",
        KeyAction::Deafen => "Toggle sound mute (deafen)",
        KeyAction::Talk => "Push or toggle to talk",
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct ActionSignalState {
    held: bool,
    awaiting_deactivate: bool,
    last_activated: Option<Instant>,
}

/// Pure state machine for portal `Activated`, `Deactivated`, and session-loss signals.
#[derive(Debug)]
pub struct PortalSignalState {
    input_mode: StoredInputMode,
    actions: BTreeMap<KeyAction, ActionSignalState>,
}

impl Default for PortalSignalState {
    fn default() -> Self {
        Self::new()
    }
}

impl PortalSignalState {
    pub fn new() -> Self {
        Self {
            input_mode: StoredInputMode::VoiceActivity,
            actions: BTreeMap::new(),
        }
    }

    /// Updates the input mode. If push-to-talk was held when leaving `PushToTalk`, returns
    /// `Released(Talk)`.
    pub fn set_input_mode(&mut self, input_mode: StoredInputMode) -> Vec<KeyEvent> {
        if self.input_mode == input_mode {
            return Vec::new();
        }
        let was_ptt_held = self.input_mode == StoredInputMode::PushToTalk
            && self.actions.get(&KeyAction::Talk).is_some_and(|s| s.held);
        self.input_mode = input_mode;
        self.actions.remove(&KeyAction::Talk);
        if was_ptt_held {
            vec![KeyEvent::Released(KeyAction::Talk)]
        } else {
            Vec::new()
        }
    }

    /// Handles a portal `Activated` signal at `now`.
    pub fn on_activated(&mut self, action: KeyAction, now: Instant) -> Option<KeyEvent> {
        if action == KeyAction::Talk && self.input_mode == StoredInputMode::VoiceActivity {
            return None;
        }
        let state = self.actions.entry(action).or_default();

        if action == KeyAction::Talk && self.input_mode == StoredInputMode::PushToTalk {
            if state.held {
                return None;
            }
            state.held = true;
            return Some(KeyEvent::Pressed(KeyAction::Talk));
        }

        // Flip actions (Mute, Deafen, and Talk in ToggleToTalk): count an `Activated` only if a
        // `Deactivated` arrived since the last one, or if the last `Activated` (counted or not) is
        // at least 1 s old.
        let allow = !state.awaiting_deactivate
            || state.last_activated.is_none_or(|prev| {
                now.saturating_duration_since(prev) >= PORTAL_ANTI_REPEAT_WINDOW
            });
        state.awaiting_deactivate = true;
        state.last_activated = Some(now);
        allow.then_some(KeyEvent::Pressed(action))
    }

    /// Handles a portal `Deactivated` signal.
    pub fn on_deactivated(&mut self, action: KeyAction) -> Option<KeyEvent> {
        let state = self.actions.entry(action).or_default();
        state.awaiting_deactivate = false;
        if action == KeyAction::Talk && self.input_mode == StoredInputMode::PushToTalk && state.held
        {
            state.held = false;
            return Some(KeyEvent::Released(KeyAction::Talk));
        }
        None
    }

    /// Releases any currently held actions when the session closes, is rebound, or the portal
    /// disappears.
    pub fn on_session_ended(&mut self) -> Vec<KeyEvent> {
        let mut out = Vec::new();
        for (&action, state) in &mut self.actions {
            if state.held {
                state.held = false;
                out.push(KeyEvent::Released(action));
            }
            state.awaiting_deactivate = false;
            state.last_activated = None;
        }
        out
    }

    pub fn is_ptt_held(&self) -> bool {
        self.input_mode == StoredInputMode::PushToTalk
            && self.actions.get(&KeyAction::Talk).is_some_and(|s| s.held)
    }
}

#[derive(Debug, Clone)]
enum BusTarget {
    Session,
    Address(String),
}

enum Command {
    Set {
        keys: KeySettings,
        input_mode: StoredInputMode,
    },
    Shutdown,
}

struct CommandChannel {
    queue: Mutex<VecDeque<Command>>,
    wake_tx: Mutex<UnixStream>,
}

impl CommandChannel {
    fn send(&self, cmd: Command) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_back(cmd);
        }
        if let Ok(mut tx) = self.wake_tx.lock() {
            let _ = tx.write(&[1]);
        }
    }

    fn drain(&self) -> Vec<Command> {
        self.queue
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }

    fn is_empty(&self) -> bool {
        self.queue.lock().map(|q| q.is_empty()).unwrap_or(true)
    }
}

pub(crate) struct PlatformBackend {
    channel: Arc<CommandChannel>,
    thread: Option<JoinHandle<()>>,
}

impl PlatformBackend {
    pub(crate) fn start(
        app_id: &'static str,
        parent: ParentWindow,
        tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
    ) -> Self {
        Self::start_with_target(app_id, parent, tell, BusTarget::Session)
    }

    pub(crate) fn start_on_address(
        app_id: &'static str,
        parent: ParentWindow,
        tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
        bus_address: String,
    ) -> Self {
        Self::start_with_target(app_id, parent, tell, BusTarget::Address(bus_address))
    }

    fn start_with_target(
        app_id: &'static str,
        parent: ParentWindow,
        tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
        target: BusTarget,
    ) -> Self {
        let (wake_tx, wake_rx) = UnixStream::pair().expect("unix socketpair");
        let _ = wake_tx.set_nonblocking(true);
        let _ = wake_rx.set_nonblocking(true);

        let channel = Arc::new(CommandChannel {
            queue: Mutex::new(VecDeque::new()),
            wake_tx: Mutex::new(wake_tx),
        });
        let thread_channel = Arc::clone(&channel);

        let thread = thread::Builder::new()
            .name("pylon-keys".into())
            .spawn(move || {
                async_io::block_on(run_portal_loop(
                    app_id,
                    parent,
                    tell,
                    target,
                    thread_channel,
                    wake_rx,
                ));
            })
            .ok();

        Self { channel, thread }
    }

    pub(crate) fn set(&self, keys: &KeySettings, input_mode: StoredInputMode) {
        self.channel.send(Command::Set {
            keys: keys.clone(),
            input_mode,
        });
    }

    pub(crate) fn capture(&self, _on: bool) -> bool {
        false
    }
}

impl Drop for PlatformBackend {
    fn drop(&mut self) {
        self.channel.send(Command::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PortalShortcutSpec {
    action: KeyAction,
    preferred_trigger: Option<String>,
}

type BoxStream<T> = Pin<Box<dyn Stream<Item = T>>>;

struct PortalConnection {
    connection: Connection,
    portal: GlobalShortcuts,
    /// Single ordered signal stream for `Activated`, `Deactivated`, and `ShortcutsChanged` so
    /// back-to-back key events are always processed in exact D-Bus arrival order.
    signals: SignalStream<'static>,
    owner_changed: BoxStream<NameOwnerChanged>,
}

enum PortalState {
    Ready(Box<PortalConnection>),
    NoPortal,
    Failed(String),
}

async fn wait_for_wake(wake_rx: &Async<UnixStream>) {
    let _ = wake_rx.readable().await;
    let mut buf = [0u8; 64];
    let _ = wake_rx.get_ref().read(&mut buf);
}

async fn wait_for_command(channel: &CommandChannel, wake_rx: &Async<UnixStream>) {
    while channel.is_empty() {
        wait_for_wake(wake_rx).await;
    }
}

fn parent_to_window_identifier(parent: &ParentWindow) -> Option<WindowIdentifier> {
    match parent {
        ParentWindow::None => None,
        ParentWindow::X11(xid) => Some(WindowIdentifier::from_xid(*xid as std::os::raw::c_ulong)),
        ParentWindow::Wayland(handle) => {
            Some(WindowIdentifier::from_xdg_foreign_exported(handle.clone()))
        }
    }
}

fn is_no_portal_error(err: &AshpdError) -> bool {
    match err {
        AshpdError::PortalNotFound(_) => true,
        AshpdError::Zbus(zerr) | AshpdError::Portal(PortalError::ZBus(zerr)) => {
            is_zbus_missing_service(zerr)
        }
        _ => false,
    }
}

fn is_fdo_missing_service(fdo: &zbus::fdo::Error) -> bool {
    match fdo {
        zbus::fdo::Error::ServiceUnknown(_)
        | zbus::fdo::Error::NameHasNoOwner(_)
        | zbus::fdo::Error::UnknownObject(_)
        | zbus::fdo::Error::UnknownInterface(_)
        | zbus::fdo::Error::UnknownMethod(_) => true,
        zbus::fdo::Error::InvalidArgs(msg) => {
            msg.contains("GlobalShortcuts") || msg.contains("No such interface")
        }
        _ => false,
    }
}

fn is_zbus_missing_service(err: &zbus::Error) -> bool {
    match err {
        zbus::Error::FDO(fdo) => is_fdo_missing_service(fdo.as_ref()),
        zbus::Error::MethodError(name, detail, _) => match name.as_str() {
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownMethod" => true,
            "org.freedesktop.DBus.Error.InvalidArgs" => detail
                .as_deref()
                .is_some_and(|m| m.contains("GlobalShortcuts") || m.contains("No such interface")),
            _ => false,
        },
        _ => false,
    }
}

fn is_refused_error(err: &AshpdError) -> bool {
    matches!(
        err,
        AshpdError::Response(ResponseError::Cancelled)
            | AshpdError::Portal(PortalError::Cancelled(_))
            | AshpdError::Portal(PortalError::NotAllowed(_))
    )
}

fn session_path_string(session: &Session<GlobalShortcuts>) -> Option<String> {
    let dbg = format!("{session:?}");
    dbg.strip_prefix("Session(\"")
        .and_then(|s| s.strip_suffix("\")"))
        .map(ToOwned::to_owned)
}

async fn subscribe_session_closed(
    connection: &Connection,
    session_path: Option<&str>,
) -> zbus::Result<SignalStream<'static>> {
    let path = session_path
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| "/org/freedesktop/portal/desktop".to_owned());
    let proxy: zbus::Proxy<'static> = zbus::proxy::Builder::new(connection)
        .interface("org.freedesktop.portal.Session")
        .path(path)
        .destination(PORTAL_BUS_NAME)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    proxy.receive_signal("Closed").await
}

async fn connect_portal(app_id: &'static str, target: &BusTarget) -> PortalState {
    let conn_res = match target {
        BusTarget::Session => Connection::session().await,
        BusTarget::Address(addr) => {
            zbus::connection::Builder::address(addr.as_str())
                .build()
                .await
        }
    };
    let connection = match conn_res {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!("pylon-keys failed to connect to session bus: {err}");
            return PortalState::Failed(format!("Session bus unavailable: {err}"));
        }
    };

    if let Ok(parsed_app_id) = AppID::from_str(app_id) {
        if let Err(err) = register_host_app_with_connection(connection.clone(), parsed_app_id).await
        {
            tracing::debug!("pylon-keys host app registration ignored: {err}");
        }
    } else {
        tracing::warn!("pylon-keys invalid app_id '{app_id}' for host app registration");
    }

    let dbus = match DBusProxy::new(&connection).await {
        Ok(proxy) => proxy,
        Err(err) => {
            tracing::warn!("pylon-keys failed to open DBus proxy: {err}");
            return PortalState::Failed(format!("DBus proxy failed: {err}"));
        }
    };

    match dbus
        .name_has_owner(PORTAL_BUS_NAME.try_into().expect("valid bus name"))
        .await
    {
        Ok(true) => {}
        Ok(false) => return PortalState::NoPortal,
        Err(err) if is_fdo_missing_service(&err) => return PortalState::NoPortal,
        Err(err) => {
            tracing::warn!("pylon-keys failed checking portal bus owner: {err}");
        }
    }

    let portal = match GlobalShortcuts::with_connection(connection.clone()).await {
        Ok(portal) => portal,
        Err(err) if is_no_portal_error(&err) => return PortalState::NoPortal,
        Err(err) => {
            tracing::warn!("pylon-keys failed opening GlobalShortcuts portal: {err}");
            return PortalState::Failed(err.to_string());
        }
    };

    // Subscribe to all GlobalShortcuts signals on a single ordered stream up front so no signal
    // is missed after BindShortcuts and back-to-back Deactivated/Activated pairs keep wire order.
    let signals = match portal.receive_all_signals().await {
        Ok(s) => s,
        Err(err) => return PortalState::Failed(err.to_string()),
    };
    let owner_changed = match dbus
        .receive_name_owner_changed_with_args(&[(0, PORTAL_BUS_NAME)])
        .await
    {
        Ok(s) => Box::pin(s) as BoxStream<NameOwnerChanged>,
        Err(err) => return PortalState::Failed(err.to_string()),
    };

    PortalState::Ready(Box::new(PortalConnection {
        connection,
        portal,
        signals,
        owner_changed,
    }))
}

struct ActiveSession {
    session: Session<GlobalShortcuts>,
    session_path: Option<String>,
    closed: SignalStream<'static>,
    bound: Vec<PortalShortcutSpec>,
}

enum SessionLoopEvent {
    Command,
    Signal(Option<Message>),
    Closed,
    OwnerLost,
}

async fn run_portal_loop(
    app_id: &'static str,
    parent: ParentWindow,
    tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
    target: BusTarget,
    channel: Arc<CommandChannel>,
    wake_rx: UnixStream,
) {
    let wake_rx = match Async::new(wake_rx) {
        Ok(rx) => rx,
        Err(err) => {
            tracing::warn!("pylon-keys failed initializing wake pipe: {err}");
            return;
        }
    };

    let mut portal_state = connect_portal(app_id, &target).await;
    let mut signal_state = PortalSignalState::new();
    let mut active: Option<ActiveSession> = None;
    let mut latest_config: Option<(KeySettings, StoredInputMode)> = None;
    let mut pending_apply = false;

    loop {
        let mut shutdown = false;
        for cmd in channel.drain() {
            match cmd {
                Command::Shutdown => {
                    shutdown = true;
                    break;
                }
                Command::Set { keys, input_mode } => {
                    latest_config = Some((keys, input_mode));
                    pending_apply = true;
                }
            }
        }
        if shutdown {
            for ev in signal_state.on_session_ended() {
                tell(ev);
            }
            if let Some(old) = active.take() {
                let _ = old.session.close().await;
            }
            break;
        }

        if pending_apply {
            pending_apply = false;
            if let Some((keys, input_mode)) = latest_config.clone() {
                apply_config(
                    app_id,
                    &parent,
                    &target,
                    &keys,
                    input_mode,
                    &mut portal_state,
                    &mut signal_state,
                    &mut active,
                    &tell,
                    &channel,
                    &wake_rx,
                )
                .await;
                continue;
            }
        }

        if let (PortalState::Ready(conn), Some(current)) = (&mut portal_state, &mut active) {
            let outcome =
                pump_active_session(conn, current, &mut signal_state, &tell, &channel, &wake_rx)
                    .await;

            match outcome {
                PumpOutcome::Command => {}
                PumpOutcome::SessionClosed => {
                    for ev in signal_state.on_session_ended() {
                        tell(ev);
                    }
                    active = None;
                }
                PumpOutcome::PortalVanished => {
                    for ev in signal_state.on_session_ended() {
                        tell(ev);
                    }
                    let previously_bound: Vec<KeyAction> =
                        current.bound.iter().map(|s| s.action).collect();
                    active = None;
                    portal_state = PortalState::NoPortal;
                    for action in previously_bound {
                        tell(KeyEvent::Status(action, KeyStatus::NoPortal));
                    }
                }
            }
        } else {
            wait_for_command(&channel, &wake_rx).await;
        }
    }
}

enum PumpOutcome {
    Command,
    SessionClosed,
    PortalVanished,
}

async fn pump_active_session(
    conn: &mut PortalConnection,
    current: &mut ActiveSession,
    signal_state: &mut PortalSignalState,
    tell: &Arc<dyn Fn(KeyEvent) + Send + Sync>,
    channel: &CommandChannel,
    wake_rx: &Async<UnixStream>,
) -> PumpOutcome {
    loop {
        let next_event = {
            let cmd_fut = async {
                wait_for_command(channel, wake_rx).await;
                SessionLoopEvent::Command
            };
            let sig_fut = async { SessionLoopEvent::Signal(conn.signals.next().await) };
            let close_fut = async {
                let _ = current.closed.next().await;
                SessionLoopEvent::Closed
            };
            let owner_fut = async {
                loop {
                    match conn.owner_changed.next().await {
                        Some(sig) => {
                            if let Ok(args) = sig.args()
                                && args.new_owner().is_none()
                            {
                                return SessionLoopEvent::OwnerLost;
                            }
                        }
                        None => return SessionLoopEvent::OwnerLost,
                    }
                }
            };

            future::or(
                future::or(cmd_fut, sig_fut),
                future::or(close_fut, owner_fut),
            )
            .await
        };

        match next_event {
            SessionLoopEvent::Command => return PumpOutcome::Command,
            SessionLoopEvent::Closed => return PumpOutcome::SessionClosed,
            SessionLoopEvent::OwnerLost => return PumpOutcome::PortalVanished,
            SessionLoopEvent::Signal(None) => return PumpOutcome::PortalVanished,
            SessionLoopEvent::Signal(Some(msg)) => {
                let header = msg.header();
                let member = header.member().map(|m| m.as_str()).unwrap_or("");
                match member {
                    "Activated" => {
                        if let Ok(sig) = msg.body().deserialize::<Activated>()
                            && matches_session(current, sig.session_handle().as_str())
                            && let Some(action) = action_from_id(sig.shortcut_id())
                            && let Some(ev) = signal_state.on_activated(action, Instant::now())
                        {
                            tell(ev);
                        }
                    }
                    "Deactivated" => {
                        if let Ok(sig) = msg.body().deserialize::<Deactivated>()
                            && matches_session(current, sig.session_handle().as_str())
                            && let Some(action) = action_from_id(sig.shortcut_id())
                            && let Some(ev) = signal_state.on_deactivated(action)
                        {
                            tell(ev);
                        }
                    }
                    "ShortcutsChanged" => {
                        if let Ok(sig) = msg.body().deserialize::<ShortcutsChanged>()
                            && matches_session(current, sig.session_handle().as_str())
                        {
                            for shortcut in sig.shortcuts() {
                                if let Some(action) = action_from_id(shortcut.id())
                                    && current.bound.iter().any(|b| b.action == action)
                                {
                                    let shown_as = Some(shortcut.trigger_description().to_owned());
                                    tell(KeyEvent::Status(action, KeyStatus::Global { shown_as }));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn matches_session(current: &ActiveSession, handle: &str) -> bool {
    current
        .session_path
        .as_deref()
        .is_none_or(|expected| expected == handle)
}

#[allow(clippy::too_many_arguments)]
async fn apply_config(
    app_id: &'static str,
    parent: &ParentWindow,
    target: &BusTarget,
    keys: &KeySettings,
    input_mode: StoredInputMode,
    portal_state: &mut PortalState,
    signal_state: &mut PortalSignalState,
    active: &mut Option<ActiveSession>,
    tell: &Arc<dyn Fn(KeyEvent) + Send + Sync>,
    channel: &Arc<CommandChannel>,
    wake_rx: &Async<UnixStream>,
) {
    for ev in signal_state.set_input_mode(input_mode) {
        tell(ev);
    }

    let assignments = resolve_assignments(keys, input_mode);
    let mut eligible: Vec<PortalShortcutSpec> = Vec::new();
    let mut immediate_statuses: Vec<(KeyAction, KeyStatus)> = Vec::new();

    for (action, slot) in assignments {
        match slot {
            SlotAssignment::Unassigned => {
                immediate_statuses.push((action, KeyStatus::Unassigned));
            }
            SlotAssignment::Duplicate(other) => {
                immediate_statuses.push((action, KeyStatus::Duplicate(other)));
            }
            SlotAssignment::Bound(combo) => {
                if !is_wayland_portal_supported(&combo) {
                    immediate_statuses.push((
                        action,
                        KeyStatus::Failed(UNSUPPORTED_WAYLAND_MSG.to_owned()),
                    ));
                } else {
                    eligible.push(PortalShortcutSpec {
                        action,
                        preferred_trigger: to_xdg_trigger(&combo),
                    });
                }
            }
        }
    }

    for (action, status) in immediate_statuses {
        tell(KeyEvent::Status(action, status));
    }

    if eligible.is_empty() {
        for ev in signal_state.on_session_ended() {
            tell(ev);
        }
        if let Some(old) = active.take() {
            let _ = old.session.close().await;
        }
        return;
    }

    // Keep the existing session if the bound shortcut list is unchanged.
    if let Some(current) = active.as_ref()
        && current.bound == eligible
    {
        return;
    }

    // Close any previous session before binding the updated set.
    for ev in signal_state.on_session_ended() {
        tell(ev);
    }
    if let Some(old) = active.take() {
        let _ = old.session.close().await;
    }

    if !matches!(portal_state, PortalState::Ready(_)) {
        *portal_state = connect_portal(app_id, target).await;
    }

    let conn = match portal_state {
        PortalState::Ready(conn) => conn,
        PortalState::NoPortal => {
            for spec in &eligible {
                tell(KeyEvent::Status(spec.action, KeyStatus::NoPortal));
            }
            return;
        }
        PortalState::Failed(msg) => {
            for spec in &eligible {
                tell(KeyEvent::Status(
                    spec.action,
                    KeyStatus::Failed(msg.clone()),
                ));
            }
            return;
        }
    };

    let session = match conn
        .portal
        .create_session(CreateSessionOptions::default())
        .await
    {
        Ok(s) => s,
        Err(err) => {
            let status = classify_portal_error(&err, portal_state);
            for spec in &eligible {
                tell(KeyEvent::Status(spec.action, status.clone()));
            }
            return;
        }
    };

    // Subscribe to Session::Closed before BindShortcuts so an immediate close is never missed.
    let session_path = session_path_string(&session);
    let closed_stream =
        match subscribe_session_closed(&conn.connection, session_path.as_deref()).await {
            Ok(s) => s,
            Err(err) => {
                let _ = session.close().await;
                let status = classify_portal_error(&AshpdError::Zbus(err), portal_state);
                for spec in &eligible {
                    tell(KeyEvent::Status(spec.action, status.clone()));
                }
                return;
            }
        };

    let shortcuts: Vec<NewShortcut> = eligible
        .iter()
        .map(|spec| {
            let mut s = NewShortcut::new(action_id(spec.action), action_description(spec.action));
            if let Some(trigger) = spec.preferred_trigger.as_deref() {
                s = s.preferred_trigger(trigger);
            }
            s
        })
        .collect();

    let window_id = parent_to_window_identifier(parent);
    let bind_fut = conn.portal.bind_shortcuts(
        &session,
        &shortcuts,
        window_id.as_ref(),
        BindShortcutsOptions::default(),
    );

    // Allow Shutdown (or a superseding command) to interrupt a pending user dialog.
    let interrupted_fut = async {
        wait_for_command(channel, wake_rx).await;
    };

    enum BindRace {
        Done(
            Box<
                Result<
                    ashpd::desktop::Request<ashpd::desktop::global_shortcuts::BindShortcuts>,
                    AshpdError,
                >,
            >,
        ),
        Interrupted,
    }

    let race = future::or(async { BindRace::Done(Box::new(bind_fut.await)) }, async {
        interrupted_fut.await;
        BindRace::Interrupted
    })
    .await;

    let request = match race {
        BindRace::Interrupted => {
            let _ = session.close().await;
            // Re-wake ourselves if commands are already queued so the main loop drains them.
            if !channel.is_empty()
                && let Ok(mut tx) = channel.wake_tx.lock()
            {
                let _ = tx.write(&[1]);
            }
            return;
        }
        BindRace::Done(res) => match *res {
            Ok(req) => req,
            Err(err) => {
                let _ = session.close().await;
                let status = classify_portal_error(&err, portal_state);
                for spec in &eligible {
                    tell(KeyEvent::Status(spec.action, status.clone()));
                }
                return;
            }
        },
    };

    match request.response() {
        Ok(bound) => {
            for spec in &eligible {
                let id = action_id(spec.action);
                let shown_as = Some(
                    bound
                        .shortcuts()
                        .iter()
                        .find(|s| s.id() == id)
                        .map(|s| s.trigger_description().to_owned())
                        .unwrap_or_default(),
                );
                tell(KeyEvent::Status(
                    spec.action,
                    KeyStatus::Global { shown_as },
                ));
            }
            *active = Some(ActiveSession {
                session,
                session_path,
                closed: closed_stream,
                bound: eligible,
            });
        }
        Err(err) => {
            let _ = session.close().await;
            let status = classify_portal_error(&err, portal_state);
            for spec in &eligible {
                tell(KeyEvent::Status(spec.action, status.clone()));
            }
        }
    }
}

fn classify_portal_error(err: &AshpdError, portal_state: &mut PortalState) -> KeyStatus {
    if is_refused_error(err) {
        KeyStatus::Refused
    } else if is_no_portal_error(err) {
        *portal_state = PortalState::NoPortal;
        KeyStatus::NoPortal
    } else {
        KeyStatus::Failed(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flip_anti_repeat_requires_deactivated_or_one_second_since_last_activated() {
        let mut s = PortalSignalState::new();
        s.set_input_mode(StoredInputMode::ToggleToTalk);
        let t0 = Instant::now();

        // First Activated triggers Mute.
        assert_eq!(
            s.on_activated(KeyAction::Mute, t0),
            Some(KeyEvent::Pressed(KeyAction::Mute))
        );
        // Repeated Activated every 300 ms without Deactivated is suppressed even past 1 s total
        // because each repeat resets the last-activated timestamp.
        assert_eq!(
            s.on_activated(KeyAction::Mute, t0 + Duration::from_millis(300)),
            None
        );
        assert_eq!(
            s.on_activated(KeyAction::Mute, t0 + Duration::from_millis(600)),
            None
        );
        assert_eq!(
            s.on_activated(KeyAction::Mute, t0 + Duration::from_millis(900)),
            None
        );
        assert_eq!(
            s.on_activated(KeyAction::Mute, t0 + Duration::from_millis(1200)),
            None
        );
        // After 1 s quiet period without Deactivated, the next Activated triggers again.
        assert_eq!(
            s.on_activated(KeyAction::Mute, t0 + Duration::from_millis(2200)),
            Some(KeyEvent::Pressed(KeyAction::Mute))
        );

        // With Deactivated in between, a quick tap within 100 ms triggers immediately.
        assert_eq!(s.on_deactivated(KeyAction::Mute), None);
        assert_eq!(
            s.on_activated(KeyAction::Mute, t0 + Duration::from_millis(2300)),
            Some(KeyEvent::Pressed(KeyAction::Mute))
        );

        // ToggleToTalk uses the same anti-repeat guard.
        assert_eq!(
            s.on_activated(KeyAction::Talk, t0),
            Some(KeyEvent::Pressed(KeyAction::Talk))
        );
        assert_eq!(
            s.on_activated(KeyAction::Talk, t0 + Duration::from_millis(100)),
            None
        );
        assert_eq!(s.on_deactivated(KeyAction::Talk), None);
        assert_eq!(
            s.on_activated(KeyAction::Talk, t0 + Duration::from_millis(150)),
            Some(KeyEvent::Pressed(KeyAction::Talk))
        );
    }

    #[test]
    fn ptt_holds_across_repeated_activated_and_releases_on_deactivated_or_session_end() {
        let mut s = PortalSignalState::new();
        s.set_input_mode(StoredInputMode::PushToTalk);
        let t0 = Instant::now();

        assert_eq!(
            s.on_activated(KeyAction::Talk, t0),
            Some(KeyEvent::Pressed(KeyAction::Talk))
        );
        assert!(s.is_ptt_held());
        // Repeated Activated while held changes nothing.
        assert_eq!(
            s.on_activated(KeyAction::Talk, t0 + Duration::from_secs(2)),
            None
        );
        // Deactivated releases.
        assert_eq!(
            s.on_deactivated(KeyAction::Talk),
            Some(KeyEvent::Released(KeyAction::Talk))
        );
        assert!(!s.is_ptt_held());
        // Extra Deactivated does nothing.
        assert_eq!(s.on_deactivated(KeyAction::Talk), None);

        // Session ending while held releases PTT.
        assert_eq!(
            s.on_activated(KeyAction::Talk, t0 + Duration::from_secs(3)),
            Some(KeyEvent::Pressed(KeyAction::Talk))
        );
        assert_eq!(
            s.on_session_ended(),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );
        assert!(!s.is_ptt_held());
    }
}
