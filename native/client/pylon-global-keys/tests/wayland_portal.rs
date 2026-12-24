// Integration tests for the Wayland GlobalShortcuts portal backend against a fake portal
// running on a private dbus-daemon, which ends with the test program however that ends. Never touches
// the user's real session bus or display :0.

#![cfg(target_os = "linux")]

use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ashpd::zbus::{
    self, Connection, Message,
    message::Type as MessageType,
    wire::{ObjectPath, OwnedObjectPath, OwnedVariant, Str, Variant},
};
use async_io::Async;
use futures_lite::{StreamExt, future, pin};
use pylon_call_api::{KeyAction, KeyCombo, KeyEvent, KeySettings, KeyStatus, StoredInputMode};
use pylon_global_keys::{GlobalKeys, ParentWindow};

const TEST_APP_ID: &str = "app.pylon.client.native";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_BUS_NAME: &str = "org.freedesktop.portal.Desktop";
const GLOBAL_SHORTCUTS_IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const REGISTRY_IFACE: &str = "org.freedesktop.host.portal.Registry";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";

static NEXT_BUS_ID: AtomicU64 = AtomicU64::new(1);

/// Has the kernel end the process that `command` starts when this thread ends, so also when this
/// program is killed. The thread has to outlive the use of the process, as a test's own does.
fn end_with_this_thread(command: &mut Command) -> &mut Command {
    use std::ffi::{c_int, c_ulong};
    // From <sys/prctl.h> and <signal.h>.
    const PR_SET_PDEATHSIG: c_int = 1;
    const SIGKILL: c_ulong = 9;
    // SAFETY: as the C library that std links declares them.
    unsafe extern "C" {
        fn prctl(option: c_int, ...) -> c_int;
        safe fn getppid() -> c_int;
    }

    let parent = std::process::id();
    // SAFETY: between fork and exec it makes two system calls and allocates nothing.
    unsafe {
        command.pre_exec(move || {
            if prctl(PR_SET_PDEATHSIG, SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Killed before the call above: nobody is left to tell.
            if getppid() as u32 != parent {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            Ok(())
        })
    }
}

struct PrivateBus {
    child: Child,
    address: String,
}

impl PrivateBus {
    fn start() -> Self {
        let id = NEXT_BUS_ID.fetch_add(1, Ordering::Relaxed);
        let config_path = std::env::temp_dir().join(format!(
            "pylon-keys-test-dbus-{}-{id}.conf",
            std::process::id()
        ));
        // An abstract socket is no file, so none can be left behind.
        let listen_addr = format!(
            "unix:abstract=pylon-keys-test-dbus-{}-{id}",
            std::process::id()
        );

        // Minimal hermetic bus config without servicedirs so no real desktop service can ever be
        // auto-activated during tests.
        let config_xml = format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>{listen_addr}</listen>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#
        );
        std::fs::write(&config_path, config_xml).expect("write private dbus config");

        let mut cmd = Command::new("dbus-daemon");
        cmd.arg(format!("--config-file={}", config_path.display()))
            .arg("--nofork")
            .arg("--nopidfile")
            .arg("--print-address=1")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = end_with_this_thread(&mut cmd)
            .spawn()
            .expect("spawn private dbus-daemon");
        let stdout = child.stdout.take().expect("dbus-daemon stdout");
        let mut reader = BufReader::new(stdout);
        let mut address = String::new();
        reader
            .read_line(&mut address)
            .expect("read private dbus-daemon address");
        let address = address.trim().to_owned();
        assert!(
            !address.is_empty(),
            "private dbus-daemon did not print an address"
        );
        // It has read it.
        let _ = std::fs::remove_file(&config_path);

        Self { child, address }
    }

    fn address(&self) -> &str {
        &self.address
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug, Clone)]
enum BindBehavior {
    /// Accept every shortcut, returning `trigger_description` mapped from `preferred_trigger`
    /// (or custom overrides by shortcut id).
    Accept { overrides: HashMap<String, String> },
    /// Accept with empty `trigger_description` for every shortcut.
    AcceptWithoutTrigger,
    /// User refused the dialog (portal response code 1 = Cancelled).
    Refuse,
}

#[derive(Debug, Clone)]
struct RecordedShortcut {
    id: String,
    preferred_trigger: Option<String>,
}

#[derive(Debug, Default)]
struct PortalLog {
    call_order: Vec<String>,
    registered_app_ids: Vec<String>,
    sessions: Vec<String>,
    closed_sessions: Vec<String>,
    binds: Vec<(String, Vec<RecordedShortcut>, String)>,
}

enum FakeAction {
    EmitActivated {
        session: String,
        shortcut_id: String,
        timestamp_ms: u64,
    },
    EmitDeactivated {
        session: String,
        shortcut_id: String,
        timestamp_ms: u64,
    },
    EmitShortcutsChanged {
        session: String,
        shortcuts: Vec<(String, String, String)>,
    },
    EmitSessionClosed {
        session: String,
    },
    DropPortal,
}

struct FakePortalControl {
    actions: Mutex<VecDeque<FakeAction>>,
    wake_tx: Mutex<UnixStream>,
    behavior: Mutex<BindBehavior>,
    log: Mutex<PortalLog>,
    log_cv: Condvar,
}

impl FakePortalControl {
    fn push(&self, action: FakeAction) {
        self.actions.lock().unwrap().push_back(action);
        let _ = self.wake_tx.lock().unwrap().write(&[1]);
    }
}

struct FakePortal {
    control: Arc<FakePortalControl>,
    thread: Option<JoinHandle<()>>,
}

impl FakePortal {
    fn start(bus_address: &str, expose_global_shortcuts: bool, behavior: BindBehavior) -> Self {
        let (wake_tx, wake_rx) = UnixStream::pair().expect("socketpair");
        let _ = wake_tx.set_nonblocking(true);
        let _ = wake_rx.set_nonblocking(true);

        let control = Arc::new(FakePortalControl {
            actions: Mutex::new(VecDeque::new()),
            wake_tx: Mutex::new(wake_tx),
            behavior: Mutex::new(behavior),
            log: Mutex::new(PortalLog::default()),
            log_cv: Condvar::new(),
        });

        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let addr = bus_address.to_owned();
        let ctl = Arc::clone(&control);
        let thread = thread::spawn(move || {
            async_io::block_on(run_fake_portal(
                addr,
                expose_global_shortcuts,
                ctl,
                wake_rx,
                ready_tx,
            ));
        });
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("fake portal startup");

        Self {
            control,
            thread: Some(thread),
        }
    }

    fn set_behavior(&self, behavior: BindBehavior) {
        *self.control.behavior.lock().unwrap() = behavior;
    }

    fn emit_activated(&self, session: &str, shortcut_id: &str, timestamp_ms: u64) {
        self.control.push(FakeAction::EmitActivated {
            session: session.to_owned(),
            shortcut_id: shortcut_id.to_owned(),
            timestamp_ms,
        });
    }

    fn emit_deactivated(&self, session: &str, shortcut_id: &str, timestamp_ms: u64) {
        self.control.push(FakeAction::EmitDeactivated {
            session: session.to_owned(),
            shortcut_id: shortcut_id.to_owned(),
            timestamp_ms,
        });
    }

    fn emit_shortcuts_changed(&self, session: &str, shortcuts: Vec<(&str, &str, &str)>) {
        self.control.push(FakeAction::EmitShortcutsChanged {
            session: session.to_owned(),
            shortcuts: shortcuts
                .into_iter()
                .map(|(id, desc, trig)| (id.to_owned(), desc.to_owned(), trig.to_owned()))
                .collect(),
        });
    }

    fn emit_session_closed(&self, session: &str) {
        self.control.push(FakeAction::EmitSessionClosed {
            session: session.to_owned(),
        });
    }

    fn disconnect_portal(&mut self) {
        self.control.push(FakeAction::DropPortal);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }

    fn wait_for_session_count(&self, count: usize) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut log = self.control.log.lock().unwrap();
        while log.sessions.len() < count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for portal session");
            let (guard, _) = self.control.log_cv.wait_timeout(log, remaining).unwrap();
            log = guard;
        }
        log.sessions[count - 1].clone()
    }

    fn log_snapshot<R>(&self, f: impl FnOnce(&PortalLog) -> R) -> R {
        let guard = self.control.log.lock().unwrap();
        f(&guard)
    }
}

impl Drop for FakePortal {
    fn drop(&mut self) {
        self.disconnect_portal();
    }
}

async fn run_fake_portal(
    address: String,
    expose_global_shortcuts: bool,
    control: Arc<FakePortalControl>,
    wake_rx: UnixStream,
    ready_tx: std::sync::mpsc::Sender<()>,
) {
    let wake_rx = Async::new(wake_rx).expect("async wake");
    let stream = zbus::connection::Builder::address(address.as_str())
        .name(PORTAL_BUS_NAME)
        .build_message_stream()
        .await
        .expect("connect fake portal");
    let conn: Connection = (&stream).into();
    let _ = ready_tx.send(());

    pin!(stream);

    enum Ev {
        Msg(Option<zbus::Result<Message>>),
        Action,
    }

    loop {
        let ev = future::or(async { Ev::Msg(stream.next().await) }, async {
            let _ = wake_rx.readable().await;
            let mut buf = [0u8; 64];
            let _ = wake_rx.get_ref().read(&mut buf);
            Ev::Action
        })
        .await;

        match ev {
            Ev::Action => {
                let actions: Vec<FakeAction> = control.actions.lock().unwrap().drain(..).collect();
                for action in actions {
                    match action {
                        FakeAction::DropPortal => return,
                        FakeAction::EmitActivated {
                            session,
                            shortcut_id,
                            timestamp_ms,
                        } => {
                            let path = ObjectPath::try_from(session.as_str()).unwrap();
                            let opts: HashMap<String, Variant<'_>> = HashMap::new();
                            let sig =
                                Message::signal(PORTAL_PATH, GLOBAL_SHORTCUTS_IFACE, "Activated")
                                    .build(&(path, shortcut_id, timestamp_ms, opts))
                                    .unwrap();
                            let _ = conn.send(&sig).await;
                        }
                        FakeAction::EmitDeactivated {
                            session,
                            shortcut_id,
                            timestamp_ms,
                        } => {
                            let path = ObjectPath::try_from(session.as_str()).unwrap();
                            let opts: HashMap<String, Variant<'_>> = HashMap::new();
                            let sig =
                                Message::signal(PORTAL_PATH, GLOBAL_SHORTCUTS_IFACE, "Deactivated")
                                    .build(&(path, shortcut_id, timestamp_ms, opts))
                                    .unwrap();
                            let _ = conn.send(&sig).await;
                        }
                        FakeAction::EmitShortcutsChanged { session, shortcuts } => {
                            let path = ObjectPath::try_from(session.as_str()).unwrap();
                            let payload = encode_shortcuts(&shortcuts);
                            let sig = Message::signal(
                                PORTAL_PATH,
                                GLOBAL_SHORTCUTS_IFACE,
                                "ShortcutsChanged",
                            )
                            .build(&(path, payload))
                            .unwrap();
                            let _ = conn.send(&sig).await;
                        }
                        FakeAction::EmitSessionClosed { session } => {
                            let details: HashMap<String, Variant<'_>> = HashMap::new();
                            let sig = Message::signal(session.as_str(), SESSION_IFACE, "Closed")
                                .build(&details)
                                .unwrap();
                            let _ = conn.send(&sig).await;
                        }
                    }
                }
            }
            Ev::Msg(None) => return,
            Ev::Msg(Some(Err(_))) => return,
            Ev::Msg(Some(Ok(msg))) => {
                if msg.message_type() != MessageType::MethodCall {
                    continue;
                }
                handle_method_call(&conn, &msg, expose_global_shortcuts, &control).await;
            }
        }
    }
}

type WireDict = HashMap<String, OwnedVariant>;
type WireShortcut = (String, WireDict);
type BindShortcutsBody = (OwnedObjectPath, Vec<WireShortcut>, String, WireDict);

fn encode_shortcuts(shortcuts: &[(String, String, String)]) -> Vec<WireShortcut> {
    shortcuts
        .iter()
        .map(|(id, desc, trig)| {
            let mut info: HashMap<String, OwnedVariant> = HashMap::new();
            info.insert(
                "description".to_owned(),
                OwnedVariant::try_from(Variant::from(Str::from(desc.as_str()))).unwrap(),
            );
            info.insert(
                "trigger_description".to_owned(),
                OwnedVariant::try_from(Variant::from(Str::from(trig.as_str()))).unwrap(),
            );
            (id.clone(), info)
        })
        .collect()
}

async fn handle_method_call(
    conn: &Connection,
    msg: &Message,
    expose_global_shortcuts: bool,
    control: &Arc<FakePortalControl>,
) {
    let hdr = msg.header();
    let iface = hdr.interface().map(|i| i.as_str()).unwrap_or("");
    let member = hdr.member().map(|m| m.as_str()).unwrap_or("");
    let path = hdr.path().map(|p| p.as_str()).unwrap_or("");
    let sender = hdr.sender().map(|s| s.as_str()).unwrap_or("");
    let sender_id = sender.trim_start_matches(':').replace('.', "_");

    match (iface, member) {
        (PROPERTIES_IFACE, "Get") => {
            let (prop_iface, prop_name): (String, String) =
                msg.body().deserialize().expect("Properties.Get body");
            if prop_iface == GLOBAL_SHORTCUTS_IFACE && !expose_global_shortcuts {
                let err = Message::error(&hdr, "org.freedesktop.DBus.Error.InvalidArgs")
                    .build(&format!("No such interface '{prop_iface}'"))
                    .unwrap();
                let _ = conn.send(&err).await;
            } else if prop_name == "version" {
                let reply = Message::method_return(&hdr)
                    .build(&Variant::U32(1))
                    .unwrap();
                let _ = conn.send(&reply).await;
            } else {
                let err = Message::error(&hdr, "org.freedesktop.DBus.Error.InvalidArgs")
                    .build(&format!("Unknown property '{prop_name}'"))
                    .unwrap();
                let _ = conn.send(&err).await;
            }
        }
        (PROPERTIES_IFACE, "GetAll") => {
            let prop_iface: String = msg.body().deserialize().expect("Properties.GetAll body");
            if prop_iface == GLOBAL_SHORTCUTS_IFACE && !expose_global_shortcuts {
                let err = Message::error(&hdr, "org.freedesktop.DBus.Error.InvalidArgs")
                    .build(&format!("No such interface '{prop_iface}'"))
                    .unwrap();
                let _ = conn.send(&err).await;
            } else {
                let mut props: HashMap<String, Variant<'_>> = HashMap::new();
                props.insert("version".to_owned(), Variant::U32(1));
                let reply = Message::method_return(&hdr).build(&props).unwrap();
                let _ = conn.send(&reply).await;
            }
        }
        (REGISTRY_IFACE, "Register") => {
            let (app_id, _opts): (String, HashMap<String, OwnedVariant>) =
                msg.body().deserialize().expect("Register body");
            {
                let mut log = control.log.lock().unwrap();
                log.call_order.push(format!("Register:{app_id}"));
                log.registered_app_ids.push(app_id);
                control.log_cv.notify_all();
            }
            let reply = Message::method_return(&hdr).build(&()).unwrap();
            let _ = conn.send(&reply).await;
        }
        (GLOBAL_SHORTCUTS_IFACE, "CreateSession") => {
            let opts: HashMap<String, OwnedVariant> =
                msg.body().deserialize().expect("CreateSession body");
            let handle_token = opts
                .get("handle_token")
                .and_then(|v| v.downcast_ref::<&str>().ok())
                .unwrap_or("h")
                .to_owned();
            let session_token = opts
                .get("session_handle_token")
                .and_then(|v| v.downcast_ref::<&str>().ok())
                .unwrap_or("s")
                .to_owned();

            let req_path =
                format!("/org/freedesktop/portal/desktop/request/{sender_id}/{handle_token}");
            let session_path =
                format!("/org/freedesktop/portal/desktop/session/{sender_id}/{session_token}");

            {
                let mut log = control.log.lock().unwrap();
                log.call_order.push("CreateSession".to_owned());
                log.sessions.push(session_path.clone());
                control.log_cv.notify_all();
            }

            let req_obj = ObjectPath::try_from(req_path.as_str()).unwrap();
            let reply = Message::method_return(&hdr).build(&req_obj).unwrap();
            let _ = conn.send(&reply).await;

            let mut results: HashMap<String, Variant<'_>> = HashMap::new();
            results.insert(
                "session_handle".to_owned(),
                Variant::from(Str::from(session_path.as_str())),
            );
            let resp = Message::signal(req_path.as_str(), REQUEST_IFACE, "Response")
                .destination(sender)
                .build(&(0u32, results))
                .unwrap();
            let _ = conn.send(&resp).await;
        }
        (GLOBAL_SHORTCUTS_IFACE, "BindShortcuts") => {
            let (session, shortcuts, parent_window, opts): BindShortcutsBody =
                msg.body().deserialize().expect("BindShortcuts body");
            let handle_token = opts
                .get("handle_token")
                .and_then(|v| v.downcast_ref::<&str>().ok())
                .unwrap_or("h")
                .to_owned();
            let req_path =
                format!("/org/freedesktop/portal/desktop/request/{sender_id}/{handle_token}");

            let recorded: Vec<RecordedShortcut> = shortcuts
                .iter()
                .map(|(id, info)| RecordedShortcut {
                    id: id.clone(),
                    preferred_trigger: info
                        .get("preferred_trigger")
                        .and_then(|v| v.downcast_ref::<&str>().ok())
                        .map(ToOwned::to_owned),
                })
                .collect();

            {
                let mut log = control.log.lock().unwrap();
                log.call_order.push("BindShortcuts".to_owned());
                log.binds
                    .push((session.to_string(), recorded.clone(), parent_window));
                control.log_cv.notify_all();
            }

            let req_obj = ObjectPath::try_from(req_path.as_str()).unwrap();
            let reply = Message::method_return(&hdr).build(&req_obj).unwrap();
            let _ = conn.send(&reply).await;

            let behavior = control.behavior.lock().unwrap().clone();
            match behavior {
                BindBehavior::Refuse => {
                    let empty: HashMap<String, Variant<'_>> = HashMap::new();
                    let resp = Message::signal(req_path.as_str(), REQUEST_IFACE, "Response")
                        .destination(sender)
                        .build(&(1u32, empty))
                        .unwrap();
                    let _ = conn.send(&resp).await;
                }
                BindBehavior::AcceptWithoutTrigger => {
                    let bound: Vec<(String, String, String)> = shortcuts
                        .iter()
                        .map(|(id, info)| {
                            let desc = info
                                .get("description")
                                .and_then(|v| v.downcast_ref::<&str>().ok())
                                .unwrap_or("")
                                .to_owned();
                            (id.clone(), desc, String::new())
                        })
                        .collect();
                    let encoded = encode_shortcuts(&bound);
                    let mut results: HashMap<String, OwnedVariant> = HashMap::new();
                    results.insert(
                        "shortcuts".to_owned(),
                        OwnedVariant::try_from(Variant::from(encoded)).unwrap(),
                    );
                    let resp = Message::signal(req_path.as_str(), REQUEST_IFACE, "Response")
                        .destination(sender)
                        .build(&(0u32, results))
                        .unwrap();
                    let _ = conn.send(&resp).await;
                }
                BindBehavior::Accept { overrides } => {
                    let bound: Vec<(String, String, String)> = shortcuts
                        .iter()
                        .map(|(id, info)| {
                            let desc = info
                                .get("description")
                                .and_then(|v| v.downcast_ref::<&str>().ok())
                                .unwrap_or("")
                                .to_owned();
                            let trig = overrides.get(id).cloned().unwrap_or_else(|| {
                                info.get("preferred_trigger")
                                    .and_then(|v| v.downcast_ref::<&str>().ok())
                                    .unwrap_or("")
                                    .to_owned()
                            });
                            (id.clone(), desc, trig)
                        })
                        .collect();
                    let encoded = encode_shortcuts(&bound);
                    let mut results: HashMap<String, OwnedVariant> = HashMap::new();
                    results.insert(
                        "shortcuts".to_owned(),
                        OwnedVariant::try_from(Variant::from(encoded)).unwrap(),
                    );
                    let resp = Message::signal(req_path.as_str(), REQUEST_IFACE, "Response")
                        .destination(sender)
                        .build(&(0u32, results))
                        .unwrap();
                    let _ = conn.send(&resp).await;
                }
            }
        }
        (SESSION_IFACE, "Close") => {
            {
                let mut log = control.log.lock().unwrap();
                log.closed_sessions.push(path.to_owned());
                control.log_cv.notify_all();
            }
            let reply = Message::method_return(&hdr).build(&()).unwrap();
            let _ = conn.send(&reply).await;
        }
        _ => {
            let err = Message::error(&hdr, "org.freedesktop.DBus.Error.UnknownMethod")
                .build(&format!("Unhandled {iface}.{member}"))
                .unwrap();
            let _ = conn.send(&err).await;
        }
    }
}

struct EventCollector {
    events: Mutex<Vec<KeyEvent>>,
    cv: Condvar,
}

impl EventCollector {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            cv: Condvar::new(),
        })
    }

    fn callback(self: &Arc<Self>) -> Arc<dyn Fn(KeyEvent) + Send + Sync> {
        let me = Arc::clone(self);
        Arc::new(move |ev| {
            me.events.lock().unwrap().push(ev);
            me.cv.notify_all();
        })
    }

    fn wait_for(&self, mut pred: impl FnMut(&[KeyEvent]) -> bool) -> Vec<KeyEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut guard = self.events.lock().unwrap();
        while !pred(&guard) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for expected KeyEvent; received so far: {:?}",
                *guard
            );
            let (g, _) = self.cv.wait_timeout(guard, remaining).unwrap();
            guard = g;
        }
        guard.clone()
    }

    fn clear(&self) {
        self.events.lock().unwrap().clear();
    }

    fn snapshot(&self) -> Vec<KeyEvent> {
        self.events.lock().unwrap().clone()
    }
}

fn combo(s: &str) -> KeyCombo {
    KeyCombo::parse(s).unwrap()
}

#[test]
fn portal_bound_registers_app_first_converts_triggers_and_handles_signals() {
    let bus = PrivateBus::start();
    let mut overrides = HashMap::new();
    overrides.insert("mute".to_owned(), "Ctrl+Shift+M".to_owned());
    overrides.insert("talk".to_owned(), "F9".to_owned());
    let portal = FakePortal::start(bus.address(), true, BindBehavior::Accept { overrides });

    let events = EventCollector::new();
    let keys = GlobalKeys::start_with_bus_address(
        TEST_APP_ID,
        ParentWindow::Wayland("exported-handle-1".into()),
        events.callback(),
        bus.address().to_owned(),
    );
    assert!(!keys.capture(true));

    keys.set(
        &KeySettings {
            mute: Some(combo("Ctrl+Shift+M")),
            deafen: Some(combo("XButton1")),
            talk: Some(combo("F9")),
        },
        StoredInputMode::PushToTalk,
    );

    let got = events.wait_for(|evs| {
        evs.contains(&KeyEvent::Status(
            KeyAction::Mute,
            KeyStatus::Global {
                shown_as: Some("Ctrl+Shift+M".into()),
            },
        )) && evs.contains(&KeyEvent::Status(
            KeyAction::Deafen,
            KeyStatus::Failed("Not supported on Wayland global shortcuts".into()),
        )) && evs.contains(&KeyEvent::Status(
            KeyAction::Talk,
            KeyStatus::Global {
                shown_as: Some("F9".into()),
            },
        ))
    });
    assert!(!got.is_empty());

    // Verify Register happened before CreateSession/BindShortcuts and triggers were converted.
    let session = portal.wait_for_session_count(1);
    portal.log_snapshot(|log| {
        assert_eq!(log.registered_app_ids, vec![TEST_APP_ID.to_owned()]);
        assert_eq!(log.call_order[0], format!("Register:{TEST_APP_ID}"));
        assert_eq!(log.call_order[1], "CreateSession");
        assert_eq!(log.call_order[2], "BindShortcuts");
        let (_, ref shortcuts, ref parent) = log.binds[0];
        assert_eq!(parent, "wayland:exported-handle-1");
        assert_eq!(shortcuts.len(), 2);
        assert_eq!(shortcuts[0].id, "mute");
        assert_eq!(
            shortcuts[0].preferred_trigger.as_deref(),
            Some("CTRL+SHIFT+m")
        );
        assert_eq!(shortcuts[1].id, "talk");
        assert_eq!(shortcuts[1].preferred_trigger.as_deref(), Some("F9"));
    });

    // ShortcutsChanged updates shown_as.
    events.clear();
    portal.emit_shortcuts_changed(&session, vec![("mute", "Mute", "Super+M")]);
    events.wait_for(|evs| {
        evs.contains(&KeyEvent::Status(
            KeyAction::Mute,
            KeyStatus::Global {
                shown_as: Some("Super+M".into()),
            },
        ))
    });

    // PTT Activated -> Pressed, repeated Activated ignored, Deactivated -> Released.
    events.clear();
    portal.emit_activated(&session, "talk", 100);
    events.wait_for(|evs| evs.contains(&KeyEvent::Pressed(KeyAction::Talk)));
    portal.emit_activated(&session, "talk", 150);
    portal.emit_deactivated(&session, "talk", 200);
    let ptt_evs = events.wait_for(|evs| evs.contains(&KeyEvent::Released(KeyAction::Talk)));
    assert_eq!(
        ptt_evs,
        vec![
            KeyEvent::Pressed(KeyAction::Talk),
            KeyEvent::Released(KeyAction::Talk),
        ]
    );

    // Rebinding with AltGr sends no preferred trigger and closes the previous session.
    events.clear();
    portal.set_behavior(BindBehavior::AcceptWithoutTrigger);
    keys.set(
        &KeySettings {
            mute: Some(combo("AltGr+A")),
            deafen: Some(combo("AltGr+A")),
            talk: Some(combo("Ctrl")),
        },
        StoredInputMode::PushToTalk,
    );
    events.wait_for(|evs| {
        evs.contains(&KeyEvent::Status(
            KeyAction::Mute,
            KeyStatus::Global {
                shown_as: Some(String::new()),
            },
        )) && evs.contains(&KeyEvent::Status(
            KeyAction::Deafen,
            KeyStatus::Duplicate(KeyAction::Mute),
        )) && evs.contains(&KeyEvent::Status(
            KeyAction::Talk,
            KeyStatus::Failed("Not supported on Wayland global shortcuts".into()),
        ))
    });
    let _session2 = portal.wait_for_session_count(2);
    portal.log_snapshot(|log| {
        assert!(log.closed_sessions.contains(&session));
        let (_, ref shortcuts, _) = log.binds[1];
        assert_eq!(shortcuts.len(), 1);
        assert_eq!(shortcuts[0].id, "mute");
        assert_eq!(shortcuts[0].preferred_trigger, None);
    });
}

#[test]
fn portal_refused_reports_refused_and_retries_on_next_set() {
    let bus = PrivateBus::start();
    let portal = FakePortal::start(bus.address(), true, BindBehavior::Refuse);
    let events = EventCollector::new();
    let keys = GlobalKeys::start_with_bus_address(
        TEST_APP_ID,
        ParentWindow::None,
        events.callback(),
        bus.address().to_owned(),
    );

    let cfg = KeySettings {
        mute: Some(combo("Ctrl+M")),
        deafen: None,
        talk: None,
    };
    keys.set(&cfg, StoredInputMode::VoiceActivity);
    events.wait_for(|evs| {
        evs.contains(&KeyEvent::Status(KeyAction::Mute, KeyStatus::Refused))
            && evs.contains(&KeyEvent::Status(KeyAction::Deafen, KeyStatus::Unassigned))
            && evs.contains(&KeyEvent::Status(KeyAction::Talk, KeyStatus::Unassigned))
    });

    // Retrying after approval succeeds.
    events.clear();
    portal.set_behavior(BindBehavior::Accept {
        overrides: HashMap::new(),
    });
    keys.set(&cfg, StoredInputMode::VoiceActivity);
    events.wait_for(|evs| {
        evs.contains(&KeyEvent::Status(
            KeyAction::Mute,
            KeyStatus::Global {
                shown_as: Some("CTRL+m".into()),
            },
        ))
    });
}

#[test]
fn portal_absent_reports_no_portal_when_service_or_interface_is_missing() {
    // Case 1: no org.freedesktop.portal.Desktop on the bus at all.
    let bus1 = PrivateBus::start();
    let events1 = EventCollector::new();
    let keys1 = GlobalKeys::start_with_bus_address(
        TEST_APP_ID,
        ParentWindow::None,
        events1.callback(),
        bus1.address().to_owned(),
    );
    keys1.set(
        &KeySettings {
            mute: Some(combo("Ctrl+M")),
            deafen: None,
            talk: Some(combo("F9")),
        },
        StoredInputMode::PushToTalk,
    );
    events1.wait_for(|evs| {
        evs.contains(&KeyEvent::Status(KeyAction::Mute, KeyStatus::NoPortal))
            && evs.contains(&KeyEvent::Status(KeyAction::Talk, KeyStatus::NoPortal))
    });
    drop(keys1);

    // Case 2: org.freedesktop.portal.Desktop exists, but lacks GlobalShortcuts interface.
    let bus2 = PrivateBus::start();
    let _portal2 = FakePortal::start(
        bus2.address(),
        false,
        BindBehavior::Accept {
            overrides: HashMap::new(),
        },
    );
    let events2 = EventCollector::new();
    let keys2 = GlobalKeys::start_with_bus_address(
        TEST_APP_ID,
        ParentWindow::None,
        events2.callback(),
        bus2.address().to_owned(),
    );
    keys2.set(
        &KeySettings {
            mute: Some(combo("Ctrl+M")),
            deafen: None,
            talk: None,
        },
        StoredInputMode::VoiceActivity,
    );
    events2.wait_for(|evs| evs.contains(&KeyEvent::Status(KeyAction::Mute, KeyStatus::NoPortal)));
}

#[test]
fn portal_no_deactivated_keeps_ptt_held_and_guards_flip_repeats() {
    let bus = PrivateBus::start();
    let portal = FakePortal::start(
        bus.address(),
        true,
        BindBehavior::Accept {
            overrides: HashMap::new(),
        },
    );
    let events = EventCollector::new();
    let keys = GlobalKeys::start_with_bus_address(
        TEST_APP_ID,
        ParentWindow::None,
        events.callback(),
        bus.address().to_owned(),
    );

    keys.set(
        &KeySettings {
            mute: Some(combo("Ctrl+M")),
            deafen: None,
            talk: Some(combo("F9")),
        },
        StoredInputMode::PushToTalk,
    );
    events.wait_for(|evs| {
        evs.iter().any(|e| {
            matches!(
                e,
                KeyEvent::Status(KeyAction::Talk, KeyStatus::Global { .. })
            )
        })
    });
    let session = portal.wait_for_session_count(1);
    events.clear();

    // PTT with no Deactivated stays held (not guessed as released).
    portal.emit_activated(&session, "talk", 10);
    events.wait_for(|evs| evs.contains(&KeyEvent::Pressed(KeyAction::Talk)));
    thread::sleep(Duration::from_millis(120));
    assert_eq!(events.snapshot(), vec![KeyEvent::Pressed(KeyAction::Talk)]);

    // Flip action (Mute) suppresses repeated Activated within 1 s without Deactivated.
    events.clear();
    portal.emit_activated(&session, "mute", 20);
    events.wait_for(|evs| evs.contains(&KeyEvent::Pressed(KeyAction::Mute)));
    portal.emit_activated(&session, "mute", 40);
    portal.emit_activated(&session, "mute", 60);
    thread::sleep(Duration::from_millis(120));
    assert_eq!(events.snapshot(), vec![KeyEvent::Pressed(KeyAction::Mute)]);

    // After Deactivated arrives, an immediate second Activated counts.
    portal.emit_deactivated(&session, "mute", 80);
    portal.emit_activated(&session, "mute", 90);
    events.wait_for(|evs| {
        evs.iter()
            .filter(|e| **e == KeyEvent::Pressed(KeyAction::Mute))
            .count()
            == 2
    });

    // After >= 1 s without Deactivated, Mute can trigger again.
    thread::sleep(Duration::from_millis(1050));
    portal.emit_activated(&session, "mute", 1200);
    events.wait_for(|evs| {
        evs.iter()
            .filter(|e| **e == KeyEvent::Pressed(KeyAction::Mute))
            .count()
            == 3
    });
}

#[test]
fn portal_session_closed_and_portal_disappearance_release_held_ptt() {
    // Case 1: Session::Closed signal while PTT is held releases Talk.
    let bus = PrivateBus::start();
    let mut portal = FakePortal::start(
        bus.address(),
        true,
        BindBehavior::Accept {
            overrides: HashMap::new(),
        },
    );
    let events = EventCollector::new();
    let keys = GlobalKeys::start_with_bus_address(
        TEST_APP_ID,
        ParentWindow::None,
        events.callback(),
        bus.address().to_owned(),
    );

    let cfg = KeySettings {
        mute: None,
        deafen: None,
        talk: Some(combo("F9")),
    };
    keys.set(&cfg, StoredInputMode::PushToTalk);
    events.wait_for(|evs| {
        evs.iter().any(|e| {
            matches!(
                e,
                KeyEvent::Status(KeyAction::Talk, KeyStatus::Global { .. })
            )
        })
    });
    let session1 = portal.wait_for_session_count(1);
    events.clear();

    portal.emit_activated(&session1, "talk", 10);
    events.wait_for(|evs| evs.contains(&KeyEvent::Pressed(KeyAction::Talk)));
    portal.emit_session_closed(&session1);
    events.wait_for(|evs| evs.contains(&KeyEvent::Released(KeyAction::Talk)));

    // Case 2: Rebind, hold PTT, then drop the portal connection (bus owner vanishes).
    events.clear();
    keys.set(&cfg, StoredInputMode::PushToTalk);
    events.wait_for(|evs| {
        evs.iter().any(|e| {
            matches!(
                e,
                KeyEvent::Status(KeyAction::Talk, KeyStatus::Global { .. })
            )
        })
    });
    let session2 = portal.wait_for_session_count(2);
    events.clear();

    portal.emit_activated(&session2, "talk", 20);
    events.wait_for(|evs| evs.contains(&KeyEvent::Pressed(KeyAction::Talk)));
    portal.disconnect_portal();
    events.wait_for(|evs| {
        evs.contains(&KeyEvent::Released(KeyAction::Talk))
            && evs.contains(&KeyEvent::Status(KeyAction::Talk, KeyStatus::NoPortal))
    });
}

#[test]
fn portal_toggle_to_talk_anti_repeat_and_mode_switch_releases_held_ptt() {
    let bus = PrivateBus::start();
    let portal = FakePortal::start(
        bus.address(),
        true,
        BindBehavior::Accept {
            overrides: HashMap::new(),
        },
    );
    let events = EventCollector::new();
    let keys = GlobalKeys::start_with_bus_address(
        TEST_APP_ID,
        ParentWindow::None,
        events.callback(),
        bus.address().to_owned(),
    );

    let cfg = KeySettings {
        mute: None,
        deafen: None,
        talk: Some(combo("F9")),
    };
    keys.set(&cfg, StoredInputMode::PushToTalk);
    events.wait_for(|evs| {
        evs.iter().any(|e| {
            matches!(
                e,
                KeyEvent::Status(KeyAction::Talk, KeyStatus::Global { .. })
            )
        })
    });
    let session = portal.wait_for_session_count(1);
    events.clear();

    // Hold PTT, then switch mode to ToggleToTalk -> releases held PTT without rebinding session.
    portal.emit_activated(&session, "talk", 10);
    events.wait_for(|evs| evs.contains(&KeyEvent::Pressed(KeyAction::Talk)));
    keys.set(&cfg, StoredInputMode::ToggleToTalk);
    events.wait_for(|evs| {
        evs.contains(&KeyEvent::Released(KeyAction::Talk))
            && evs.contains(&KeyEvent::Status(KeyAction::Deafen, KeyStatus::Unassigned))
    });

    // Verify the existing session was reused (no second dialog).
    portal.log_snapshot(|log| assert_eq!(log.sessions.len(), 1));

    // In ToggleToTalk, repeated Activated without Deactivated is suppressed, while
    // Deactivated followed by Activated toggles immediately.
    events.clear();
    portal.emit_activated(&session, "talk", 20);
    events.wait_for(|evs| evs.contains(&KeyEvent::Pressed(KeyAction::Talk)));
    portal.emit_activated(&session, "talk", 30);
    portal.emit_deactivated(&session, "talk", 40);
    portal.emit_activated(&session, "talk", 50);
    events.wait_for(|evs| {
        evs.iter()
            .filter(|e| **e == KeyEvent::Pressed(KeyAction::Talk))
            .count()
            == 2
    });
    assert_eq!(
        events.snapshot(),
        vec![
            KeyEvent::Pressed(KeyAction::Talk),
            KeyEvent::Pressed(KeyAction::Talk),
        ]
    );
}

const LEFT_ALONE: &str = "PYLON_KEYS_TEST_LEFT_ALONE";

// Does nothing in a run of the tests: the test below starts it in a process of its own.
#[test]
fn a_process_that_is_killed_with_its_bus_running() {
    let Some(tell) = std::env::var_os(LEFT_ALONE) else {
        return;
    };
    let bus = PrivateBus::start();
    let new = PathBuf::from(&tell).with_extension("new");
    std::fs::write(&new, bus.child.id().to_string()).unwrap();
    std::fs::rename(new, tell).unwrap();
    thread::sleep(Duration::from_secs(60));
}

#[test]
fn the_bus_is_gone_within_a_second_of_its_test_program_being_killed() {
    let tell =
        std::env::temp_dir().join(format!("pylon-keys-test-dbus-{}.pid", std::process::id()));
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "a_process_that_is_killed_with_its_bus_running"])
        .env(LEFT_ALONE, &tell)
        .stdout(Stdio::null());
    let mut program = end_with_this_thread(&mut command).spawn().unwrap();
    let started = Instant::now();
    while !tell.exists() {
        assert!(started.elapsed() < Duration::from_secs(5), "no bus");
        thread::sleep(Duration::from_millis(5));
    }
    let bus = std::fs::read_to_string(&tell).unwrap();
    std::fs::remove_file(&tell).unwrap();
    let process = PathBuf::from("/proc").join(bus);
    let name = std::fs::read_to_string(process.join("comm")).unwrap();
    assert_eq!(name.trim(), "dbus-daemon");

    program.kill().unwrap();
    let killed = Instant::now();
    while process.exists() {
        assert!(killed.elapsed() < Duration::from_secs(1), "it runs on");
        thread::sleep(Duration::from_millis(5));
    }
    program.wait().unwrap();
}
