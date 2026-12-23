// Keeps the display and system awake while remote video is visibly displayed.
//
// Linux: requests `InhibitFlags::IDLE | InhibitFlags::SUSPEND` via `ashpd`'s Inhibit portal on a
// background thread so D-Bus calls never block the UI thread.
// Windows: acquires a power request with both `PowerRequestDisplayRequired` and
// `PowerRequestSystemRequired` via `PowerCreateRequest` / `PowerSetRequest`.
// Refusals are logged once and never fail or abort the application.

/// Platform handle that toggles display-and-system wake inhibition on demand.
pub struct DisplayAwake {
    active: bool,
    inner: PlatformAwake,
}

impl DisplayAwake {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            active: false,
            inner: PlatformAwake::new(reason.into()),
        }
    }

    /// Updates whether the display should be kept awake. No-op when the state is unchanged.
    pub fn set(&mut self, keep_awake: bool) {
        if self.active == keep_awake {
            return;
        }
        self.active = keep_awake;
        self.inner.set(keep_awake);
    }

    pub fn is_active(&self) -> bool {
        self.active
    }
}

impl Drop for DisplayAwake {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            self.inner.set(false);
        }
    }
}

#[cfg(target_os = "linux")]
struct PlatformAwake {
    reason: String,
    tx: Option<std::sync::mpsc::Sender<bool>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl PlatformAwake {
    fn new(reason: String) -> Self {
        Self {
            reason,
            tx: None,
            worker: None,
        }
    }

    fn ensure_worker(&mut self) -> Option<&std::sync::mpsc::Sender<bool>> {
        if self.tx.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<bool>();
            let reason = self.reason.clone();
            match std::thread::Builder::new()
                .name("pylon-display-awake".into())
                .spawn(move || linux_awake_worker(reason, rx))
            {
                Ok(handle) => {
                    self.tx = Some(tx);
                    self.worker = Some(handle);
                }
                Err(err) => {
                    tracing::warn!(%err, "failed to spawn display awake worker thread");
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

#[cfg(target_os = "linux")]
fn linux_awake_worker(reason: String, rx: std::sync::mpsc::Receiver<bool>) {
    use ashpd::desktop::{
        Request,
        inhibit::{InhibitFlags, InhibitOptions, InhibitProxy},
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
                    let proxy = InhibitProxy::new().await?;
                    let req = proxy
                        .inhibit(
                            None,
                            InhibitFlags::IDLE | InhibitFlags::SUSPEND,
                            InhibitOptions::default().set_reason(reason.as_str()),
                        )
                        .await?;
                    req.response()?;
                    Ok::<Request<()>, ashpd::Error>(req)
                }
                .await;
                match result {
                    Ok(req) => {
                        tracing::debug!("acquired display wake inhibition via portal");
                        active_request = Some(req);
                    }
                    Err(err) => {
                        if !logged_failure {
                            tracing::warn!(%err, "display wake inhibition refused or unavailable");
                            logged_failure = true;
                        }
                    }
                }
            } else if !desired
                && let Some(req) = active_request.take()
                && let Err(err) = req.close().await
            {
                tracing::debug!(%err, "failed to close display wake inhibition request");
            }
        }

        if let Some(req) = active_request.take() {
            let _ = req.close().await;
        }
    });
}

#[cfg(target_os = "windows")]
struct WinPowerRequest {
    handle: windows::Win32::Foundation::HANDLE,
    // `PowerCreateRequest` references the UTF-16 buffer for the lifetime of the request handle.
    _reason: Vec<u16>,
}

#[cfg(target_os = "windows")]
impl WinPowerRequest {
    fn acquire(reason: &str) -> Result<Self, String> {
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
        if let Err(err) = unsafe { PowerSetRequest(handle, PowerRequestDisplayRequired) } {
            let _ = unsafe { CloseHandle(handle) };
            return Err(format!("PowerSetRequest(DisplayRequired) failed: {err}"));
        }
        if let Err(err) = unsafe { PowerSetRequest(handle, PowerRequestSystemRequired) } {
            let _ = unsafe { PowerClearRequest(handle, PowerRequestDisplayRequired) };
            let _ = unsafe { CloseHandle(handle) };
            return Err(format!("PowerSetRequest(SystemRequired) failed: {err}"));
        }
        Ok(Self {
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
            let _ = PowerClearRequest(self.handle, PowerRequestDisplayRequired);
            let _ = PowerClearRequest(self.handle, PowerRequestSystemRequired);
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(target_os = "windows")]
struct PlatformAwake {
    reason: String,
    request: Option<WinPowerRequest>,
    logged_failure: bool,
}

#[cfg(target_os = "windows")]
impl PlatformAwake {
    fn new(reason: String) -> Self {
        Self {
            reason,
            request: None,
            logged_failure: false,
        }
    }

    fn set(&mut self, keep_awake: bool) {
        if keep_awake && self.request.is_none() {
            match WinPowerRequest::acquire(&self.reason) {
                Ok(req) => {
                    tracing::info!(
                        "display wake power request accepted (DisplayRequired + SystemRequired)"
                    );
                    self.request = Some(req);
                }
                Err(err) => {
                    if !self.logged_failure {
                        tracing::warn!(%err, "display wake power request refused");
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
    fn new(_reason: String) -> Self {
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
        assert!(!awake.is_active());
        awake.set(false);
        assert!(!awake.is_active());
        awake.set(true);
        assert!(awake.is_active());
        awake.set(true);
        assert!(awake.is_active());
        awake.set(false);
        assert!(!awake.is_active());
    }
}
