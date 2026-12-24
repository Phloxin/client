// Where a Linux desktop tells of the user's input: the compositor's `ext-idle-notify`, or one of
// three D-Bus services that are asked every few seconds.

mod services;
#[cfg(test)]
pub(crate) mod test_compositor;
mod wayland;

use std::{
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixStream,
    },
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use self::wayland::Seats;
use crate::notifications::session_bus::Bus;

/// How often a D-Bus service is asked.
const ASK_EVERY: Duration = Duration::from_secs(5);

/// The last that is known.
enum Reading {
    Unknown,
    Seats(Seats),
    Asked { idle: Duration, at: Instant },
}

impl Reading {
    fn idle_for(&self, now: Instant) -> Option<Duration> {
        match self {
            Self::Unknown => None,
            Self::Seats(seats) => seats.idle_for(now),
            // An answer that is not renewed says nothing about now.
            Self::Asked { idle, at } => {
                (now.saturating_duration_since(*at) < 3 * ASK_EVERY).then_some(*idle)
            }
        }
    }
}

type Shared = Arc<Mutex<Reading>>;

pub(super) struct IdleTime {
    reading: Shared,
    /// Its other end is readable once this is dropped, which ends the thread.
    _alive: Option<UnixStream>,
}

impl IdleTime {
    pub(super) fn start() -> Self {
        Self::start_on(compositor_socket(), Bus::Session)
    }

    fn start_on(compositor: Option<PathBuf>, bus: Bus) -> Self {
        let reading = Arc::new(Mutex::new(Reading::Unknown));
        let shared = Arc::clone(&reading);
        let alive = UnixStream::pair().and_then(|(alive, stop)| {
            thread::Builder::new()
                .name("pylon-idle".into())
                .spawn(move || follow(compositor, bus, &stop, &shared))?;
            Ok(alive)
        });
        if let Err(err) = &alive {
            tracing::warn!(%err, "the user's idle time is not followed");
        }
        Self {
            reading,
            _alive: alive.ok(),
        }
    }

    pub(super) fn idle_for(&self) -> Option<Duration> {
        self.reading.lock().unwrap().idle_for(Instant::now())
    }
}

fn compositor_socket() -> Option<PathBuf> {
    let display = std::env::var_os("WAYLAND_DISPLAY").filter(|name| !name.is_empty())?;
    // An absolute name replaces the folder.
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(display))
}

fn follow(compositor: Option<PathBuf>, bus: Bus, stop: &UnixStream, shared: &Shared) {
    if let Some(stream) = compositor.and_then(|socket| UnixStream::connect(socket).ok()) {
        match wayland::follow(stream, stop, shared) {
            Ok(()) => return,
            Err(why) => tracing::debug!(%why, "no idle time from the compositor"),
        }
        *shared.lock().unwrap() = Reading::Unknown;
    }
    services::follow(bus, stop, shared);
}

/// Waits until `other` (if any) is readable or the time is up. False once the thread has to end.
fn wait(stop: &UnixStream, other: Option<RawFd>, timeout: Option<Duration>) -> bool {
    let mut fds = [stop.as_raw_fd(), other.unwrap_or(-1)].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let timeout = timeout.map_or(-1, |time| time.as_millis() as libc::c_int);
    loop {
        // SAFETY: `fds` is an array of two that outlives the call; poll skips a negative fd.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if ready >= 0 {
            return fds[0].revents == 0;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
}
