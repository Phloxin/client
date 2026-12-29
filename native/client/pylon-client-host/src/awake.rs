// Keeps the display and system awake while remote video is visibly displayed (`DisplayAwake`), or
// the system alone for as long as the user wants it (`SystemAwake`). The two are independent.
//
// Linux: requests `InhibitFlags::IDLE | InhibitFlags::SUSPEND`, or `SUSPEND` alone, via `ashpd`'s
// Inhibit portal on a background thread so D-Bus calls never block the UI thread.
// Windows: acquires a power request with both `PowerRequestDisplayRequired` and
// `PowerRequestSystemRequired`, or the latter alone, via `PowerCreateRequest` / `PowerSetRequest`.
// Refusals are logged once and never fail or abort the application.

/// What is to stay awake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    DisplayAndSystem,
    System,
}

struct Awake {
    active: bool,
    inner: PlatformAwake,
}

impl Awake {
    fn new(what: What, reason: String) -> Self {
        Self {
            active: false,
            inner: PlatformAwake::new(what, reason),
        }
    }

    fn set(&mut self, keep_awake: bool) {
        if self.active == keep_awake {
            return;
        }
        self.active = keep_awake;
        self.inner.set(keep_awake);
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// Platform handle that toggles display-and-system wake inhibition on demand.
pub struct DisplayAwake(Awake);

impl DisplayAwake {
    pub fn new(reason: impl Into<String>) -> Self {
        Self(Awake::new(What::DisplayAndSystem, reason.into()))
    }

    /// Updates whether the display should be kept awake. No-op when the state is unchanged.
    pub fn set(&mut self, keep_awake: bool) {
        self.0.set(keep_awake);
    }

    pub fn is_active(&self) -> bool {
        self.0.active
    }
}

/// Keeps the system from suspending on its own. The display may still turn off.
pub struct SystemAwake(Awake);

impl SystemAwake {
    pub fn new(reason: impl Into<String>) -> Self {
        Self(Awake::new(What::System, reason.into()))
    }

    /// Updates whether the system should be kept awake. No-op when the state is unchanged.
    pub fn set(&mut self, keep_awake: bool) {
        self.0.set(keep_awake);
    }

    pub fn is_active(&self) -> bool {
        self.0.active
    }
}

#[cfg(target_os = "linux")]
struct PlatformAwake {
    what: What,
    reason: String,
    #[cfg(test)]
    bus: Option<String>,
    tx: Option<std::sync::mpsc::Sender<bool>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl PlatformAwake {
    fn new(what: What, reason: String) -> Self {
        Self {
            what,
            reason,
            #[cfg(test)]
            bus: None,
            tx: None,
            worker: None,
        }
    }

    fn ensure_worker(&mut self) -> Option<&std::sync::mpsc::Sender<bool>> {
        if self.tx.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<bool>();
            let what = self.what;
            let reason = self.reason.clone();
            #[cfg(test)]
            let bus = self.bus.clone();
            #[cfg(not(test))]
            let bus = None;
            match std::thread::Builder::new()
                .name(
                    match what {
                        What::DisplayAndSystem => "pylon-display-awake",
                        What::System => "pylon-system-awake",
                    }
                    .into(),
                )
                .spawn(move || linux_awake_worker(what, reason, bus, rx))
            {
                Ok(handle) => {
                    self.tx = Some(tx);
                    self.worker = Some(handle);
                }
                Err(err) => {
                    tracing::warn!(%err, ?what, "failed to spawn awake worker thread");
                }
            }
        }
        self.tx.as_ref()
    }

    fn set(&mut self, keep_awake: bool) {
        if keep_awake {
            if let Some(tx) = self.ensure_worker() {
                let _ = tx.send(true);
            }
        } else if let Some(tx) = &self.tx {
            let _ = tx.send(false);
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for PlatformAwake {
    fn drop(&mut self) {
        self.tx.take();
        // Let the worker finish closing any open portal request without blocking the UI
        // indefinitely if the session bus is unresponsive.
        let _ = self.worker.take();
    }
}

/// `bus` is the address of the bus to ask on, None for the session's.
#[cfg(target_os = "linux")]
fn linux_awake_worker(
    what: What,
    reason: String,
    bus: Option<String>,
    rx: std::sync::mpsc::Receiver<bool>,
) {
    use ashpd::desktop::{
        Request,
        inhibit::{InhibitFlags, InhibitOptions, InhibitProxy},
    };

    let flags = match what {
        What::DisplayAndSystem => InhibitFlags::IDLE | InhibitFlags::SUSPEND,
        What::System => InhibitFlags::SUSPEND,
    };
    futures_lite::future::block_on(async move {
        let mut active_request: Option<Request<()>> = None;
        let mut logged_failure = false;

        while let Ok(mut desired) = rx.recv() {
            // Coalesce rapid state flips to the latest requested value.
            while let Ok(newer) = rx.try_recv() {
                desired = newer;
            }
            if desired && active_request.is_none() {
                let result = async {
                    let proxy = match &bus {
                        None => InhibitProxy::new().await?,
                        Some(address) => {
                            let connection = zbus::connection::Builder::address(address.as_str())
                                .build()
                                .await?;
                            InhibitProxy::with_connection(connection).await?
                        }
                    };
                    let req = proxy
                        .inhibit(
                            None,
                            flags,
                            InhibitOptions::default().set_reason(reason.as_str()),
                        )
                        .await?;
                    req.response()?;
                    Ok::<Request<()>, ashpd::Error>(req)
                }
                .await;
                match result {
                    Ok(req) => {
                        tracing::debug!(?what, "acquired wake inhibition via portal");
                        active_request = Some(req);
                    }
                    Err(err) => {
                        if !logged_failure {
                            tracing::warn!(%err, ?what, "wake inhibition refused or unavailable");
                            logged_failure = true;
                        }
                    }
                }
            } else if !desired
                && let Some(req) = active_request.take()
                && let Err(err) = req.close().await
            {
                tracing::debug!(%err, ?what, "failed to close wake inhibition request");
            }
        }

        if let Some(req) = active_request.take() {
            let _ = req.close().await;
        }
    });
}

#[cfg(target_os = "windows")]
struct WinPowerRequest {
    what: What,
    handle: windows::Win32::Foundation::HANDLE,
    // `PowerCreateRequest` references the UTF-16 buffer for the lifetime of the request handle.
    _reason: Vec<u16>,
}

#[cfg(target_os = "windows")]
impl WinPowerRequest {
    fn acquire(what: What, reason: &str) -> Result<Self, String> {
        use windows::{
            Win32::{
                Foundation::CloseHandle,
                System::{
                    Power::{
                        PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired,
                        PowerRequestSystemRequired, PowerSetRequest,
                    },
                    Threading::{
                        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
                    },
                },
            },
            core::PWSTR,
        };

        // Win32 ABI constant from `winnt.h` (`POWER_REQUEST_CONTEXT_VERSION = 0`).
        const POWER_REQUEST_CONTEXT_VERSION: u32 = 0;

        let mut wide: Vec<u16> = reason.encode_utf16().chain([0]).collect();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(wide.as_mut_ptr()),
            },
        };
        // SAFETY: `context` points to `wide`, which stays alive in `Self` until `CloseHandle`.
        let handle = unsafe { PowerCreateRequest(&context) }
            .map_err(|err| format!("PowerCreateRequest failed: {err}"))?;

        // SAFETY: `handle` is a valid power request handle owned by this struct.
        if what == What::DisplayAndSystem
            && let Err(err) = unsafe { PowerSetRequest(handle, PowerRequestDisplayRequired) }
        {
            let _ = unsafe { CloseHandle(handle) };
            return Err(format!("PowerSetRequest(DisplayRequired) failed: {err}"));
        }
        if let Err(err) = unsafe { PowerSetRequest(handle, PowerRequestSystemRequired) } {
            if what == What::DisplayAndSystem {
                let _ = unsafe { PowerClearRequest(handle, PowerRequestDisplayRequired) };
            }
            let _ = unsafe { CloseHandle(handle) };
            return Err(format!("PowerSetRequest(SystemRequired) failed: {err}"));
        }
        Ok(Self {
            what,
            handle,
            _reason: wide,
        })
    }
}

#[cfg(target_os = "windows")]
impl Drop for WinPowerRequest {
    fn drop(&mut self) {
        use windows::Win32::{
            Foundation::CloseHandle,
            System::Power::{
                PowerClearRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired,
            },
        };
        // SAFETY: `self.handle` is a live power request handle owned exclusively by `self`.
        unsafe {
            if self.what == What::DisplayAndSystem {
                let _ = PowerClearRequest(self.handle, PowerRequestDisplayRequired);
            }
            let _ = PowerClearRequest(self.handle, PowerRequestSystemRequired);
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(target_os = "windows")]
struct PlatformAwake {
    what: What,
    reason: String,
    request: Option<WinPowerRequest>,
    logged_failure: bool,
}

#[cfg(target_os = "windows")]
impl PlatformAwake {
    fn new(what: What, reason: String) -> Self {
        Self {
            what,
            reason,
            request: None,
            logged_failure: false,
        }
    }

    fn set(&mut self, keep_awake: bool) {
        if keep_awake && self.request.is_none() {
            match WinPowerRequest::acquire(self.what, &self.reason) {
                Ok(req) => {
                    tracing::info!(what = ?self.what, "wake power request accepted");
                    self.request = Some(req);
                }
                Err(err) => {
                    if !self.logged_failure {
                        tracing::warn!(%err, what = ?self.what, "wake power request refused");
                        self.logged_failure = true;
                    }
                }
            }
        } else if !keep_awake {
            self.request = None;
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
struct PlatformAwake;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
impl PlatformAwake {
    fn new(_what: What, _reason: String) -> Self {
        Self
    }
    fn set(&mut self, _keep_awake: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_tracks_active_state_without_failing_when_portal_absent() {
        let mut awake = DisplayAwake::new("Watching call video");
        // A bus of the test's own that nobody is on, and not the user's, whose portal would answer.
        #[cfg(target_os = "linux")]
        let bus = crate::notifications::private_bus::PrivateBus::start();
        #[cfg(target_os = "linux")]
        {
            awake.0.inner.bus = Some(bus.address().into());
        }
        assert!(!awake.is_active());
        awake.set(false);
        assert!(!awake.is_active());
        awake.set(true);
        assert!(awake.is_active());
        awake.set(true);
        assert!(awake.is_active());
        awake.set(false);
        assert!(!awake.is_active());
        // The thread takes the last of what waits for it, so now it does ask for the portal, and
        // comes to its end and not to a panic.
        #[cfg(target_os = "linux")]
        {
            awake.set(true);
            awake.0.inner.tx.take();
            let worker = awake.0.inner.worker.take().unwrap();
            assert!(worker.join().is_ok());
            assert!(awake.is_active());
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod portal_tests {
    use std::{collections::HashMap, sync::mpsc};

    use zbus::{Connection, OwnedObjectPath, OwnedVariant, interface, message::Header};

    use super::*;
    use crate::notifications::private_bus::{PrivateBus, expect};

    #[derive(Debug, PartialEq)]
    enum Call {
        Inhibit { flags: u32, reason: String },
        Close,
    }

    struct Portal(mpsc::Sender<Call>);

    #[interface(name = "org.freedesktop.portal.Inhibit")]
    impl Portal {
        async fn inhibit(
            &self,
            _window: String,
            flags: u32,
            options: HashMap<String, OwnedVariant>,
            #[zbus(header)] header: Header<'_>,
            #[zbus(connection)] connection: &Connection,
        ) -> OwnedObjectPath {
            let text = |name: &str| -> String {
                let value = options[name].downcast_ref::<&str>().unwrap();
                value.to_owned()
            };
            let caller = header.sender().unwrap().to_owned();
            let path = format!(
                "/org/freedesktop/portal/desktop/request/{}/{}",
                caller.trim_start_matches(':').replace('.', "_"),
                text("handle_token")
            );
            let request = Request(self.0.clone());
            connection
                .object_server()
                .at(path.as_str(), request)
                .await
                .unwrap();
            let _ = self.0.send(Call::Inhibit {
                flags,
                reason: text("reason"),
            });
            connection
                .emit_signal(
                    Some(caller),
                    path.as_str(),
                    "org.freedesktop.portal.Request",
                    "Response",
                    &(0u32, HashMap::<String, OwnedVariant>::new()),
                )
                .await
                .unwrap();
            OwnedObjectPath::try_from(path).unwrap()
        }

        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }
    }

    struct Request(mpsc::Sender<Call>);

    #[interface(name = "org.freedesktop.portal.Request")]
    impl Request {
        fn close(&self) {
            let _ = self.0.send(Call::Close);
        }
    }

    fn portal(bus: &PrivateBus) -> (Connection, mpsc::Receiver<Call>) {
        let (tx, calls) = mpsc::channel();
        let portal = bus.play(
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            Portal(tx),
        );
        (portal, calls)
    }

    #[test]
    fn the_system_alone_and_the_display_are_kept_awake_independently() {
        const SUSPEND: u32 = 4;
        const IDLE: u32 = 8;
        let bus = PrivateBus::start();
        let (_portal, calls) = portal(&bus);
        let inhibit = |flags, reason: &str| Call::Inhibit {
            flags,
            reason: reason.into(),
        };

        let mut system = SystemAwake::new("Kept awake by a setting");
        system.0.inner.bus = Some(bus.address().into());
        let mut display = DisplayAwake::new("Watching call video");
        display.0.inner.bus = Some(bus.address().into());

        system.set(true);
        assert_eq!(expect(&calls), inhibit(SUSPEND, "Kept awake by a setting"));
        display.set(true);
        assert_eq!(
            expect(&calls),
            inhibit(SUSPEND | IDLE, "Watching call video")
        );
        display.set(false);
        assert_eq!(expect(&calls), Call::Close);
        assert!(system.is_active() && !display.is_active());
        // The first is still held: letting go of it is what closes it.
        assert!(calls.try_recv().is_err());
        drop(system);
        assert_eq!(expect(&calls), Call::Close);
    }
}

#[cfg(all(test, windows))]
mod power_request_tests {
    use std::process::Command;

    use super::*;
    use crate::attention::windows::desktop::{skipped, turn};

    /// The parts of Windows' own list of what keeps it awake that name `reason`. None when this
    /// process may not see the list: that takes an administrator.
    fn listed(reason: &str) -> Option<Vec<String>> {
        let list = Command::new("powercfg").arg("/requests").output().unwrap();
        if !list.status.success() {
            return None;
        }
        let list = String::from_utf8_lossy(&list.stdout);
        let mut part = "";
        let mut parts = Vec::new();
        for line in list.lines() {
            if let Some(name) = line.strip_suffix(':') {
                part = name;
            } else if line.contains(reason) {
                parts.push(part.to_owned());
            }
        }
        Some(parts)
    }

    #[test]
    fn windows_lists_the_system_alone_for_as_long_as_it_is_kept_awake() {
        const REASON: &str = "Pylon test: the system";
        let mut system = SystemAwake::new(REASON);
        system.set(true);
        assert!(system.0.inner.request.is_some());
        let Some(parts) = listed(REASON) else {
            skipped(
                "windows_lists_the_system_alone_for_as_long_as_it_is_kept_awake",
                "only an administrator sees the list",
            );
            return;
        };
        assert_eq!(parts, ["SYSTEM"]);
        system.set(false);
        assert_eq!(listed(REASON).unwrap(), [""; 0]);
        system.set(true);
        assert_eq!(listed(REASON).unwrap(), ["SYSTEM"]);
        drop(system);
        assert_eq!(listed(REASON).unwrap(), [""; 0]);
    }

    #[test]
    fn windows_takes_both_requests_at_once_and_each_ends_by_itself() {
        let test = "windows_takes_both_requests_at_once_and_each_ends_by_itself";
        // Without a display to keep on, Windows refuses that part.
        let Some(_turn) = turn(test) else {
            return;
        };
        let mut system = SystemAwake::new("Pylon test: the system");
        let mut display = DisplayAwake::new("Pylon test: the display");
        system.set(true);
        display.set(true);
        assert!(system.0.inner.request.is_some() && display.0.inner.request.is_some());
        display.set(false);
        assert!(system.0.inner.request.is_some() && display.0.inner.request.is_none());
    }
}
