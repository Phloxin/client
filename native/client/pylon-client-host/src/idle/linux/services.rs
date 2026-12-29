// The D-Bus services that answer how long the session has been idle, in the order they are asked.

use std::{os::unix::net::UnixStream, time::Duration, time::Instant};

use zbus::{Connection, fdo::DBusProxy, names::BusName};

use super::{ASK_EVERY, Reading, Shared, wait};
use crate::notifications::session_bus::{Bus, has_owner};

const FREEDESKTOP: &str = "org.freedesktop.ScreenSaver";
const KDE: &str = "org.kde.screensaver";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Mutter,
    Freedesktop,
    Kde,
}

const SOURCES: [Source; 3] = [Source::Mutter, Source::Freedesktop, Source::Kde];

pub(super) fn follow(bus: Bus, stop: &UnixStream, shared: &Shared) {
    let Some(connection) = zbus::block_on(bus.connect("idle time")) else {
        return;
    };
    loop {
        let idle = zbus::block_on(ask(&connection));
        *shared.lock().unwrap() = match idle {
            Some(idle) => Reading::Asked {
                idle,
                at: Instant::now(),
            },
            None => Reading::Unknown,
        };
        if !wait(stop, None, Some(ASK_EVERY)) {
            return;
        }
    }
}

/// The first answer there is.
async fn ask(connection: &Connection) -> Option<Duration> {
    let dbus = DBusProxy::new(connection).await.ok()?;
    for source in SOURCES {
        match source.ask(connection, &dbus).await {
            Ok(Some(idle)) => return Some(idle),
            Ok(None) => {}
            // Plasma's service is there on Wayland too, and refuses.
            Err(err) => tracing::debug!(%err, ?source, "no idle time"),
        }
    }
    None
}

impl Source {
    /// None when the service is not running. It is not started for this.
    async fn ask(
        self,
        connection: &Connection,
        dbus: &DBusProxy<'_>,
    ) -> zbus::Result<Option<Duration>> {
        let (name, path, interface, method) = match self {
            Self::Mutter => (
                "org.gnome.Mutter.IdleMonitor",
                "/org/gnome/Mutter/IdleMonitor/Core",
                "org.gnome.Mutter.IdleMonitor",
                "GetIdletime",
            ),
            Self::Freedesktop => (
                FREEDESKTOP,
                "/org/freedesktop/ScreenSaver",
                FREEDESKTOP,
                "GetSessionIdleTime",
            ),
            Self::Kde => (
                KDE,
                "/ScreenSaver",
                "org.freedesktop.ScreenSaver",
                "GetSessionIdleTime",
            ),
        };
        if !has_owner(dbus, name).await? {
            return Ok(None);
        }
        let answer = connection
            .call_method(Some(name), path, Some(interface), method, &())
            .await?;
        let body = answer.body();
        Ok(Some(match self {
            Self::Mutter => Duration::from_millis(body.deserialize::<u64>()?),
            Self::Kde => Duration::from_millis(body.deserialize::<u32>()?.into()),
            // Specified in seconds. Plasma, which has both names, answers in milliseconds.
            Self::Freedesktop if same_owner(dbus).await => {
                Duration::from_millis(body.deserialize::<u32>()?.into())
            }
            Self::Freedesktop => Duration::from_secs(body.deserialize::<u32>()?.into()),
        }))
    }
}

async fn same_owner(dbus: &DBusProxy<'_>) -> bool {
    let owner = async |name: &'static str| {
        let name = BusName::try_from(name).ok()?;
        dbus.get_name_owner(name).await.ok()
    };
    match owner(KDE).await {
        Some(kde) => owner(FREEDESKTOP).await == Some(kde),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use zbus::{block_on, fdo, interface};

    use super::{
        super::{IdleTime, Reading},
        *,
    };
    use crate::notifications::private_bus::{PrivateBus, until};

    struct Mutter(u64);

    #[interface(name = "org.gnome.Mutter.IdleMonitor")]
    impl Mutter {
        fn get_idletime(&self) -> u64 {
            self.0
        }
    }

    /// None refuses, as Plasma does on Wayland.
    struct ScreenSaver(Option<u32>);

    #[interface(name = "org.freedesktop.ScreenSaver")]
    impl ScreenSaver {
        fn get_session_idle_time(&self) -> fdo::Result<u32> {
            self.0
                .ok_or_else(|| fdo::Error::NotSupported("not on this platform".into()))
        }
    }

    fn mutter(bus: &PrivateBus, answer: u64) -> Connection {
        bus.play(
            "org.gnome.Mutter.IdleMonitor",
            "/org/gnome/Mutter/IdleMonitor/Core",
            Mutter(answer),
        )
    }

    fn freedesktop(bus: &PrivateBus, answer: Option<u32>) -> Connection {
        bus.play(
            FREEDESKTOP,
            "/org/freedesktop/ScreenSaver",
            ScreenSaver(answer),
        )
    }

    fn kde(bus: &PrivateBus, answer: Option<u32>) -> Connection {
        bus.play(KDE, "/ScreenSaver", ScreenSaver(answer))
    }

    #[test]
    fn the_services_are_asked_in_order_and_the_first_that_runs_answers() {
        let bus = PrivateBus::start();
        let connection = bus.connect();
        let answer = || block_on(ask(&connection));
        assert_eq!(answer(), None);
        let _kde = kde(&bus, Some(61_000));
        assert_eq!(answer(), Some(Duration::from_secs(61)));
        let _freedesktop = freedesktop(&bus, Some(62));
        assert_eq!(answer(), Some(Duration::from_secs(62)));
        let _mutter = mutter(&bus, 63_500);
        assert_eq!(answer(), Some(Duration::from_millis(63_500)));
    }

    #[test]
    fn a_service_that_refuses_is_passed_over() {
        let bus = PrivateBus::start();
        let connection = bus.connect();
        let _freedesktop = freedesktop(&bus, None);
        assert_eq!(block_on(ask(&connection)), None);
        let _kde = kde(&bus, Some(5_000));
        assert_eq!(block_on(ask(&connection)), Some(Duration::from_secs(5)));
    }

    #[test]
    fn one_program_under_both_screen_saver_names_answers_in_milliseconds() {
        let bus = PrivateBus::start();
        let connection = bus.connect();
        let plasma = freedesktop(&bus, Some(90_000));
        assert_eq!(
            block_on(ask(&connection)),
            Some(Duration::from_secs(90_000))
        );
        block_on(plasma.request_name(KDE)).unwrap();
        assert_eq!(block_on(ask(&connection)), Some(Duration::from_secs(90)));
    }

    #[test]
    fn without_a_compositor_the_services_are_asked() {
        let bus = PrivateBus::start();
        let _mutter = mutter(&bus, 120_000);
        let idle = IdleTime::start_on(None, bus.bus());
        until("an answer", || {
            idle.idle_for() == Some(Duration::from_secs(120))
        });
    }

    #[test]
    fn an_answer_that_was_not_renewed_for_15_s_is_unknown() {
        let at = Instant::now();
        let reading = Reading::Asked {
            idle: Duration::from_secs(70),
            at,
        };
        let after = |seconds| reading.idle_for(at + Duration::from_secs(seconds));
        assert_eq!(after(14), Some(Duration::from_secs(70)));
        assert_eq!(after(15), None);
    }
}
