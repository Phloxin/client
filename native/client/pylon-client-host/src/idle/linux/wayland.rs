// `ext-idle-notify-v1` on a connection of its own. It gives no number, only that a seat has had no
// input for a time that was asked for, and that it has some again. With a short time asked for, the
// number follows from when the first of the two came.

use std::{
    collections::HashMap,
    os::{fd::AsRawFd, unix::net::UnixStream},
    time::{Duration, Instant},
};

use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{wl_registry, wl_seat::WlSeat},
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};

use super::{Reading, Shared, wait};

/// The time without input after which a seat counts as idle here.
const QUIET: Duration = Duration::from_secs(5);

/// The compositor's seats, by the number each was announced under, with when it was last told idle.
#[derive(Default)]
pub(super) struct Seats(HashMap<u32, Option<Instant>>);

impl Seats {
    /// The idle time of the seat that had input last. None without a seat.
    pub(super) fn idle_for(&self, now: Instant) -> Option<Duration> {
        self.0
            .values()
            .map(|idled| {
                idled.map_or(Duration::ZERO, |at| {
                    now.saturating_duration_since(at) + QUIET
                })
            })
            .min()
    }
}

struct Watch {
    notifier: Option<ExtIdleNotifierV1>,
    seats: HashMap<u32, (WlSeat, Option<ExtIdleNotificationV1>)>,
    shared: Shared,
}

impl Watch {
    fn change(&self, change: impl FnOnce(&mut HashMap<u32, Option<Instant>>)) {
        let mut reading = self.shared.lock().unwrap();
        if !matches!(*reading, Reading::Seats(_)) {
            *reading = Reading::Seats(Seats::default());
        }
        if let Reading::Seats(seats) = &mut *reading {
            change(&mut seats.0);
        }
    }

    /// Asks for the notifications of the seats that have none yet.
    fn ask(&mut self, queue: &QueueHandle<Self>) {
        let Some(notifier) = &self.notifier else {
            return;
        };
        let quiet = QUIET.as_millis() as u32;
        let mut new = Vec::new();
        for (name, (seat, notification)) in &mut self.seats {
            if notification.is_none() {
                // Since version 2 there is one that follows input alone. The other never comes
                // while something keeps the display awake, as a watched stream does.
                *notification = Some(if notifier.version() >= 2 {
                    notifier.get_input_idle_notification(quiet, seat, queue, *name)
                } else {
                    notifier.get_idle_notification(quiet, seat, queue, *name)
                });
                new.push(*name);
            }
        }
        if !new.is_empty() {
            self.change(|seats| seats.extend(new.into_iter().map(|name| (name, None))));
        }
    }
}

/// Follows the seats until the thread has to end (Ok), or says why the compositor cannot tell.
pub(super) fn follow(stream: UnixStream, stop: &UnixStream, shared: &Shared) -> Result<(), String> {
    let connection = Connection::from_socket(stream).map_err(|err| err.to_string())?;
    let mut events: EventQueue<Watch> = connection.new_event_queue();
    let queue = events.handle();
    connection.display().get_registry(&queue, ());
    let mut watch = Watch {
        notifier: None,
        seats: HashMap::new(),
        shared: Shared::clone(shared),
    };
    events
        .roundtrip(&mut watch)
        .map_err(|err| err.to_string())?;
    if watch.notifier.is_none() {
        return Err("it has no ext-idle-notify".into());
    }
    loop {
        events
            .dispatch_pending(&mut watch)
            .map_err(|err| err.to_string())?;
        watch.ask(&queue);
        events.flush().map_err(|err| err.to_string())?;
        // None: events came in meanwhile and wait to be dispatched.
        let Some(read) = events.prepare_read() else {
            continue;
        };
        if !wait(stop, Some(read.connection_fd().as_raw_fd()), None) {
            return Ok(());
        }
        read.read().map_err(|err| err.to_string())?;
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Watch {
    fn event(
        watch: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if interface == WlSeat::interface().name {
                    let seat = registry.bind(name, 1, queue, ());
                    watch.seats.insert(name, (seat, None));
                } else if interface == ExtIdleNotifierV1::interface().name {
                    watch.notifier = Some(registry.bind(name, version.min(2), queue, ()));
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some((_, notification)) = watch.seats.remove(&name) {
                    if let Some(notification) = notification {
                        notification.destroy();
                    }
                    watch.change(|seats| {
                        seats.remove(&name);
                    });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtIdleNotificationV1, u32> for Watch {
    fn event(
        watch: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let idled = match event {
            ext_idle_notification_v1::Event::Idled => Some(Instant::now()),
            ext_idle_notification_v1::Event::Resumed => None,
            _ => return,
        };
        // Not for a seat that has gone meanwhile.
        watch.change(|seats| {
            if let Some(seat) = seats.get_mut(name) {
                *seat = idled;
            }
        });
    }
}

delegate_noop!(Watch: ignore WlSeat);
delegate_noop!(Watch: ExtIdleNotifierV1);

#[cfg(test)]
mod tests {
    use std::{io::Write, thread};

    use super::{
        super::{
            IdleTime,
            test_compositor::{Asked, Compositor, message, word},
        },
        *,
    };
    use crate::notifications::{
        private_bus::{expect, until},
        session_bus::Bus,
    };

    #[test]
    fn the_time_counts_from_the_input_before_the_event_and_ends_with_new_input() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut seats = Seats::default();
        assert_eq!(seats.idle_for(start), None);
        seats.0.insert(1, None);
        assert_eq!(seats.idle_for(after(3)), Some(Duration::ZERO));
        seats.0.insert(1, Some(after(5)));
        assert_eq!(seats.idle_for(after(5)), Some(QUIET));
        assert_eq!(seats.idle_for(after(905)), Some(Duration::from_secs(905)));
        seats.0.insert(1, None);
        assert_eq!(seats.idle_for(after(906)), Some(Duration::ZERO));
    }

    #[test]
    fn of_two_seats_the_one_with_the_later_input_counts() {
        let start = Instant::now();
        let mut seats = Seats::default();
        seats.0.insert(1, Some(start));
        seats.0.insert(2, Some(start + Duration::from_secs(60)));
        let now = start + Duration::from_secs(100);
        assert_eq!(seats.idle_for(now), Some(Duration::from_secs(40) + QUIET));
        seats.0.insert(2, None);
        assert_eq!(seats.idle_for(now), Some(Duration::ZERO));
    }

    fn idle_time(compositor: &Compositor) -> IdleTime {
        // Its bus is one that is not there.
        let bus = std::env::temp_dir().join("pylon-no-such-bus");
        IdleTime::start_on(
            Some(compositor.socket.clone()),
            Bus::Address(format!("unix:path={}", bus.display())),
        )
    }

    /// The first idle notification asked for: the request, the notification's id and the timeout.
    fn notification(compositor: &Compositor) -> (u32, u32, u32) {
        let mut notifier = None;
        loop {
            match expect(&compositor.asked) {
                Asked::Bound { interface, id } if interface == "ext_idle_notifier_v1" => {
                    notifier = Some(id);
                }
                Asked::Request {
                    object,
                    request,
                    body,
                } if Some(object) == notifier => {
                    return (request, word(&body, 0), word(&body, 1));
                }
                _ => {}
            }
        }
    }

    const IDLED: u32 = 0;
    const RESUMED: u32 = 1;

    #[test]
    fn the_compositors_events_give_the_time_and_a_lost_connection_ends_it() {
        let compositor = Compositor::start(&[(1, "wl_seat", 9), (2, "ext_idle_notifier_v1", 2)]);
        let idle = idle_time(&compositor);
        let (request, notification, timeout) = notification(&compositor);
        // The one that nothing which keeps the display awake holds back.
        assert_eq!((request, timeout), (2, 5000));
        let mut stream = expect(&compositor.stream);
        until("a seat with input", || {
            idle.idle_for() == Some(Duration::ZERO)
        });
        stream
            .write_all(&message(notification, IDLED, &[]))
            .unwrap();
        until("5 s without input", || {
            idle.idle_for().is_some_and(|time| time >= QUIET)
        });
        assert!(idle.idle_for().unwrap() < QUIET + Duration::from_secs(5));
        stream
            .write_all(&message(notification, RESUMED, &[]))
            .unwrap();
        until("input again", || idle.idle_for() == Some(Duration::ZERO));
        stream.shutdown(std::net::Shutdown::Both).unwrap();
        until("nothing known", || idle.idle_for().is_none());
    }

    #[test]
    fn a_compositor_with_the_first_version_is_asked_for_what_that_has() {
        let compositor = Compositor::start(&[(4, "ext_idle_notifier_v1", 1), (7, "wl_seat", 5)]);
        let _idle = idle_time(&compositor);
        let (request, _, timeout) = notification(&compositor);
        assert_eq!((request, timeout), (1, 5000));
    }

    #[test]
    fn a_compositor_without_the_protocol_is_left_for_the_services() {
        let bus = crate::notifications::private_bus::PrivateBus::start();
        let _kde = bus.play("org.kde.screensaver", "/ScreenSaver", Kde);
        let compositor = Compositor::start(&[(1, "wl_seat", 9)]);
        let idle = IdleTime::start_on(Some(compositor.socket.clone()), bus.bus());
        until("the service's answer", || {
            idle.idle_for() == Some(Duration::from_secs(77))
        });
    }

    struct Kde;

    #[zbus::interface(name = "org.freedesktop.ScreenSaver")]
    impl Kde {
        fn get_session_idle_time(&self) -> u32 {
            77_000
        }
    }

    #[test]
    fn with_neither_compositor_nor_bus_the_time_is_unknown() {
        let idle = IdleTime::start_on(None, Bus::Address("unix:path=/pylon-no-such-bus".into()));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(idle.idle_for(), None);
    }
}
