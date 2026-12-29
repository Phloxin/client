// The I/O loop's wait between polls. Off Windows it is a sleep.
// On Windows a sleep of 200 microseconds took about 0.87 ms, and the pacer fell behind.
//
// PYLON_MEDIA_WAIT chooses the Windows way, a switch for measurement and support:
// - `sleep`: the thread sleeps until the deadline.
// - `event`: the socket's read event (`WSAEventSelect`) and a high resolution waitable timer in
//   one `WaitForMultipleObjects`: a packet from the node wakes the loop at once, the timer at the
//   deadline.
// - `spin`: `event` for a wait of 1 ms or more, and for a shorter one a spin that looks at the
//   socket's read event until the deadline.
// The default is `DEFAULT` below.

use std::{
    net::UdpSocket,
    time::{Duration, Instant},
};

/// Sleeps for `wait`, using a high-resolution waitable timer on Windows so frame and audio pacing
/// loops do not oversleep to the 15.6 ms system timer tick.
pub(crate) fn sleep_for(wait: Duration) {
    if wait.is_zero() {
        return;
    }
    #[cfg(windows)]
    sleep_win::sleep_for(wait);
    #[cfg(not(windows))]
    std::thread::sleep(wait);
}

#[cfg(windows)]
mod sleep_win {
    use std::{
        cell::RefCell,
        ptr::null,
        time::Duration,
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
            TIMER_ALL_ACCESS, WaitForSingleObject,
        },
    };

    struct Timer(HANDLE);

    impl Drop for Timer {
        fn drop(&mut self) {
            // SAFETY: handle owned by this thread-local timer.
            unsafe { CloseHandle(self.0) };
        }
    }

    thread_local! {
        static TIMER: RefCell<Option<Result<Timer, ()>>> = const { RefCell::new(None) };
    }

    pub(super) fn sleep_for(wait: Duration) {
        TIMER.with_borrow_mut(|slot| {
            if slot.is_none() {
                // SAFETY: plain timer creation; handle owned by `Timer` when non-null.
                let h = unsafe {
                    CreateWaitableTimerExW(
                        null(),
                        null(),
                        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                        TIMER_ALL_ACCESS,
                    )
                };
                *slot = Some(if h.is_null() { Err(()) } else { Ok(Timer(h)) });
            }
            match slot {
                Some(Ok(timer)) => {
                    let due = -((wait.as_nanos() / 100).max(1).min(i64::MAX as u128) as i64);
                    let bound = wait.as_millis().min(u128::from(u32::MAX - 2)) as u32 + 2;
                    // SAFETY: thread-local handle owned by `timer`, stack-owned due time.
                    let ok = unsafe { SetWaitableTimer(timer.0, &due, 0, None, null(), 0) != 0 };
                    if ok {
                        // SAFETY: thread-local handle owned by `timer`.
                        unsafe { WaitForSingleObject(timer.0, bound) };
                        return;
                    }
                    std::thread::sleep(wait);
                }
                _ => std::thread::sleep(wait),
            }
        });
    }
}

/// Waits until `deadline`, or on Windows (`event`, `spin`) until a packet comes on `socket` if
/// that is sooner.
pub(crate) fn until(socket: &UdpSocket, deadline: Instant) {
    #[cfg(all(target_os = "windows", feature = "encode"))]
    imp::until(socket, deadline);
    #[cfg(not(all(target_os = "windows", feature = "encode")))]
    {
        let _ = socket;
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
    }
}

#[cfg(all(target_os = "windows", feature = "encode"))]
mod imp {
    use std::{
        cell::RefCell,
        net::UdpSocket,
        os::windows::io::AsRawSocket,
        sync::OnceLock,
        time::{Duration, Instant},
    };

    use ::windows::Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        Networking::WinSock::{FD_READ, SOCKET, WSACloseEvent, WSACreateEvent, WSAEVENT, WSAEnumNetworkEvents, WSAEventSelect, WSANETWORKEVENTS},
        System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
            WaitForSingleObject,
        },
    };

    /// The ways to wait.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Way {
        Sleep,
        Event,
        Spin,
    }

    /// The way when the variable is not set: `event` cost no more CPU than `sleep`
    /// (35.9 against 36.8 % of one core, 3 runs each), kept the send queue under 50 ms as both
    /// did, and was not worse in probe 3; `spin` cost 1.3 cores.
    const DEFAULT: Way = Way::Event;
    /// Below this `spin` spins, from here on it waits as `event` does.
    const SPIN_BELOW: Duration = Duration::from_millis(1);

    fn way() -> Way {
        static WAY: OnceLock<Way> = OnceLock::new();
        *WAY.get_or_init(|| {
            let way = match std::env::var("PYLON_MEDIA_WAIT").as_deref() {
                Err(_) => DEFAULT,
                Ok("sleep") => Way::Sleep,
                Ok("event") => Way::Event,
                Ok("spin") => Way::Spin,
                Ok(other) => {
                    tracing::warn!(value = other, default = ?DEFAULT, "PYLON_MEDIA_WAIT is sleep, event or spin");
                    DEFAULT
                }
            };
            tracing::info!(?way, "I/O loop wait");
            way
        })
    }

    /// The socket's read event and the timer, made on the loop's thread for its socket.
    struct Waiter {
        socket: SOCKET,
        event: WSAEVENT,
        timer: HANDLE,
    }

    impl Waiter {
        fn new(socket: SOCKET) -> Result<Waiter, String> {
            // SAFETY: plain calls; what they make is owned by the waiter, which closes it.
            unsafe {
                let event = WSACreateEvent().map_err(|e| format!("WSACreateEvent: {e}"))?;
                let timer = match CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) {
                    Ok(timer) => timer,
                    Err(error) => {
                        let _ = WSACloseEvent(event);
                        return Err(format!("CreateWaitableTimerExW: {error}"));
                    }
                };
                let waiter = Waiter { socket, event, timer };
                // The socket stays non-blocking (it was already).
                if WSAEventSelect(socket, Some(event), FD_READ as i32) != 0 {
                    return Err(format!("WSAEventSelect: {}", ::windows::core::Error::from_thread()));
                }
                Ok(waiter)
            }
        }

        fn event(&self) -> HANDLE {
            HANDLE(self.event.0 as *mut _)
        }

        /// The read event is set again only by a new packet (it is reset here, and every read
        /// re-enables it).
        fn reset(&self) {
            let mut events = WSANETWORKEVENTS::default();
            // SAFETY: the socket and event this waiter selected, an owned out value.
            unsafe { WSAEnumNetworkEvents(self.socket, self.event, &mut events) };
        }

        /// Waits for a packet or `wait`.
        fn wait(&self, wait: Duration) {
            // Relative, in 100 ns units.
            let due = -((wait.as_nanos() / 100).max(1) as i64);
            // SAFETY: the waiter's own handles, an owned due time.
            unsafe {
                if SetWaitableTimer(self.timer, &due, 0, None, None, false).is_err() {
                    std::thread::sleep(wait);
                    return;
                }
                // A safety bound in case the timer never comes.
                let bound = wait.as_millis() as u32 + 2;
                if WaitForMultipleObjects(&[self.event(), self.timer], false, bound) == WAIT_OBJECT_0 {
                    self.reset();
                }
            }
        }

        /// Spins until a packet or `deadline`.
        fn spin(&self, deadline: Instant) {
            while Instant::now() < deadline {
                // SAFETY: the waiter's own event, looked at without waiting.
                if unsafe { WaitForSingleObject(self.event(), 0) } == WAIT_OBJECT_0 {
                    self.reset();
                    return;
                }
                std::hint::spin_loop();
            }
        }
    }

    impl Drop for Waiter {
        fn drop(&mut self) {
            // SAFETY: the waiter's own handles. The socket's selection is left: it is gone or goes
            // with its socket, and its handle may already be another socket's.
            unsafe {
                let _ = CloseHandle(self.timer);
                let _ = WSACloseEvent(self.event);
            }
        }
    }

    thread_local! {
        /// The loop thread's waiter, `Err` once one could not be made (then it sleeps).
        static WAITER: RefCell<Option<Result<Waiter, ()>>> = const { RefCell::new(None) };
    }

    pub(super) fn until(socket: &UdpSocket, deadline: Instant) {
        let way = way();
        let wait = deadline.saturating_duration_since(Instant::now());
        if way == Way::Sleep || wait.is_zero() {
            std::thread::sleep(wait);
            return;
        }
        let raw = SOCKET(socket.as_raw_socket() as usize);
        WAITER.with_borrow_mut(|waiter| {
            if !matches!(waiter, Some(Ok(w)) if w.socket == raw) && !matches!(waiter, Some(Err(()))) {
                *waiter = Some(Waiter::new(raw).map_err(|error| tracing::warn!(%error, "the I/O loop sleeps instead")));
            }
            match waiter {
                Some(Ok(waiter)) if way == Way::Spin && wait < SPIN_BELOW => waiter.spin(deadline),
                Some(Ok(waiter)) => waiter.wait(wait),
                _ => std::thread::sleep(wait),
            }
        });
    }
}

/// A receiving loop's wait. A receiver keeps no pacing, so instead of polling it blocks until a
/// packet comes on its socket, another thread wakes it (`Wake`), or a deadline, whichever is first:
/// with nothing to do it wakes only for str0m's timers. On Unix `poll(2)` on the socket and one
/// end of a socket pair the waker writes to; on Windows the socket's read event (`WSAEventSelect`),
/// an event the waker sets and a high resolution waitable timer in one `WaitForMultipleObjects`.
pub(crate) use recv::{RecvWait, Wake};

#[cfg(unix)]
mod recv {
    use std::{
        io,
        net::UdpSocket,
        os::{fd::AsRawFd, unix::net::UnixDatagram},
        sync::Arc,
        time::Instant,
    };

    /// Wakes a `RecvWait` from another thread.
    #[derive(Clone)]
    pub(crate) struct Wake(Arc<UnixDatagram>);

    impl Wake {
        pub fn wake(&self) {
            // A full buffer means a wake is pending already.
            let _ = self.0.send(&[1]);
        }
    }

    pub(crate) struct RecvWait {
        woken: UnixDatagram,
    }

    impl RecvWait {
        pub fn new(_socket: &UdpSocket) -> io::Result<(RecvWait, Wake)> {
            let (woken, wake) = UnixDatagram::pair()?;
            woken.set_nonblocking(true)?;
            wake.set_nonblocking(true)?;
            Ok((RecvWait { woken }, Wake(Arc::new(wake))))
        }

        /// Blocks until `socket` is readable, a wake, or `deadline`.
        pub fn wait(&self, socket: &UdpSocket, deadline: Instant) {
            let wait = deadline.saturating_duration_since(Instant::now());
            // In whole milliseconds, rounded up: a loop woken before its deadline would only
            // wait again.
            let ms = wait.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
            let mut fds = [
                libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.woken.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            // SAFETY: two pollfds the array owns, of descriptors that outlive the call. An error
            // (an interrupting signal) is a wake like any other: the loop looks again.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
            if ready > 0 && fds[1].revents != 0 {
                let mut drained = [0u8; 16];
                while self.woken.recv(&mut drained).is_ok() {}
            }
        }
    }
}

#[cfg(windows)]
mod recv {
    use std::{
        io,
        net::UdpSocket,
        os::windows::io::AsRawSocket,
        ptr::{null, null_mut},
        sync::Arc,
        time::Instant,
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        Networking::WinSock::{FD_READ, SOCKET, WSACloseEvent, WSACreateEvent, WSAEVENT, WSAEnumNetworkEvents, WSAEventSelect, WSANETWORKEVENTS},
        System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
            WaitForMultipleObjects,
        },
    };

    /// An auto-reset event: each wait it ends takes its setting.
    struct Event(HANDLE);

    // SAFETY: an event handle is set and waited on from any thread.
    unsafe impl Send for Event {}
    unsafe impl Sync for Event {}

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: the event's own handle.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Wakes a `RecvWait` from another thread.
    #[derive(Clone)]
    pub(crate) struct Wake(Arc<Event>);

    impl Wake {
        pub fn wake(&self) {
            // SAFETY: an event this waker keeps open.
            unsafe { SetEvent(self.0.0) };
        }
    }

    pub(crate) struct RecvWait {
        socket: SOCKET,
        readable: WSAEVENT,
        woken: Arc<Event>,
        /// `None` where Windows makes no high resolution timer: the wait's own timeout, in whole
        /// milliseconds, stands in.
        timer: Option<HANDLE>,
    }

    // SAFETY: the handles are the wait's own, used by one thread at a time.
    unsafe impl Send for RecvWait {}

    impl RecvWait {
        /// The socket must outlive the wait. It stays non-blocking (it was already).
        pub fn new(socket: &UdpSocket) -> io::Result<(RecvWait, Wake)> {
            // SAFETY: plain calls; what they make is owned by the wait and the waker, which close it.
            unsafe {
                let woken = CreateEventW(null(), 0, 0, null());
                if woken.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let woken = Arc::new(Event(woken));
                let readable = WSACreateEvent();
                if readable == 0 {
                    return Err(io::Error::last_os_error());
                }
                let timer = CreateWaitableTimerExW(null(), null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
                let socket = socket.as_raw_socket() as SOCKET;
                let wait = RecvWait { socket, readable, woken: woken.clone(), timer: (!timer.is_null()).then_some(timer) };
                if WSAEventSelect(socket, readable, FD_READ as i32) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok((wait, Wake(woken)))
            }
        }

        /// Blocks until the socket is readable, a wake, or `deadline`.
        pub fn wait(&self, socket: &UdpSocket, deadline: Instant) {
            debug_assert_eq!(socket.as_raw_socket() as SOCKET, self.socket);
            let wait = deadline.saturating_duration_since(Instant::now());
            let ms = wait.as_nanos().div_ceil(1_000_000).min(u128::from(u32::MAX - 3)) as u32;
            let handles = [self.readable as HANDLE, self.woken.0, self.timer.unwrap_or(null_mut())];
            // SAFETY: the wait's own handles, an owned due time.
            unsafe {
                // Relative, in 100 ns units.
                let due = -((wait.as_nanos() / 100).max(1) as i64);
                let timed = self.timer.is_some_and(|timer| SetWaitableTimer(timer, &due, 0, None, null(), 0) != 0);
                // With the timer, a bound in case it never comes.
                let (count, bound) = if timed { (3, ms + 2) } else { (2, ms) };
                if WaitForMultipleObjects(count, handles.as_ptr(), 0, bound) == WAIT_OBJECT_0 {
                    // The read event is set again only by a new packet.
                    let mut events = WSANETWORKEVENTS::default();
                    WSAEnumNetworkEvents(self.socket, self.readable, &mut events);
                }
            }
        }
    }

    impl Drop for RecvWait {
        fn drop(&mut self) {
            // SAFETY: the wait's own handles. The socket's selection is left: the socket is gone
            // or goes after the wait, and its handle may already be another socket's.
            unsafe {
                if let Some(timer) = self.timer {
                    CloseHandle(timer);
                }
                WSACloseEvent(self.readable);
            }
        }
    }
}
