// Whether the user asked the system for less motion.

/// `true` when the system asks programs to move as little as they can, `false` when it does not or
/// does not say. On Linux it waits for the desktop's answer, half a second at most: not for the
/// window's thread.
pub fn reduced_motion() -> bool {
    platform::reduced_motion().unwrap_or(false)
}

#[cfg(windows)]
mod platform {
    use windows::{
        Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        },
        core::BOOL,
    };

    /// The switch "Animation effects" of the accessibility settings, which is on when things may
    /// move.
    pub(super) fn reduced_motion() -> Option<bool> {
        let mut animates = BOOL::from(true);
        // SAFETY: for this question the system writes one BOOL to the pointer, which outlives the
        // call.
        let read = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&raw mut animates).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        match read {
            Ok(()) => Some(!animates.as_bool()),
            Err(err) => {
                tracing::debug!(%err, "Windows does not say whether things may move");
                None
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn windows_always_says() {
            assert!(super::reduced_motion().is_some());
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::{sync::mpsc, thread, time::Duration};

    use zbus::{Connection, OwnedVariant};

    use crate::notifications::session_bus::Bus;

    /// How long the desktop may take, a portal that has to be started first included.
    const ANSWERS_WITHIN: Duration = Duration::from_millis(500);

    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const SETTINGS: &str = "org.freedesktop.portal.Settings";

    pub(super) fn reduced_motion() -> Option<bool> {
        ask(Bus::Session)
    }

    fn ask(bus: Bus) -> Option<bool> {
        let (tell, answer) = mpsc::channel();
        // A thread of its own, which is left alone when the time is up.
        thread::Builder::new()
            .name("pylon-motion".into())
            .spawn(move || {
                let _ = tell.send(zbus::block_on(async {
                    read(&bus.connect("reduced motion").await?).await
                }));
            })
            .ok()?;
        answer.recv_timeout(ANSWERS_WITHIN).ok().flatten()
    }

    /// What all desktops can say, else GNOME's own switch, which GTK's portal hands on.
    async fn read(connection: &Connection) -> Option<bool> {
        let wish = setting(connection, "org.freedesktop.appearance", "reduced-motion").await;
        if let Some(wish) = wish.and_then(|wish| wish.downcast_ref::<u32>().ok()) {
            // 0 is no preference, and so is any number that is not known.
            return Some(wish == 1);
        }
        let gnome = "org.gnome.desktop.interface";
        let animates = setting(connection, gnome, "enable-animations").await?;
        animates.downcast_ref::<bool>().ok().map(|moves| !moves)
    }

    /// `Read`, all that the portal's first version has, wraps its value once more than `ReadOne`:
    /// `downcast_ref` takes both.
    async fn setting(connection: &Connection, of: &str, key: &str) -> Option<OwnedVariant> {
        for method in ["ReadOne", "Read"] {
            let answer = connection
                .call_method(Some(PORTAL), PATH, Some(SETTINGS), method, &(of, key))
                .await
                .and_then(|answer| answer.body().deserialize::<OwnedVariant>());
            match answer {
                Ok(value) => return Some(value),
                Err(why) => tracing::debug!(%why, of, key, method, "the desktop does not say"),
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        use std::{collections::HashMap, time::Instant};

        use zbus::{Str, Variant, fdo, interface};

        use super::*;
        use crate::notifications::private_bus::PrivateBus;

        type Known = HashMap<(&'static str, &'static str), OwnedVariant>;

        const WISH: (&str, &str) = ("org.freedesktop.appearance", "reduced-motion");
        const GNOME: (&str, &str) = ("org.gnome.desktop.interface", "enable-animations");

        fn answer(known: &Known, of: &str, key: &str) -> fdo::Result<OwnedVariant> {
            let value = known.iter().find(|((o, k), _)| (*o, *k) == (of, key));
            let (_, value) = value.ok_or(fdo::Error::Failed("not found".into()))?;
            Ok(value.try_clone().unwrap())
        }

        struct Portal(Known);

        #[interface(name = "org.freedesktop.portal.Settings")]
        impl Portal {
            fn read_one(&self, of: &str, key: &str) -> fdo::Result<OwnedVariant> {
                answer(&self.0, of, key)
            }
        }

        struct OldPortal(Known);

        #[interface(name = "org.freedesktop.portal.Settings")]
        impl OldPortal {
            fn read(&self, of: &str, key: &str) -> fdo::Result<OwnedVariant> {
                let value = Variant::from(answer(&self.0, of, key)?);
                Ok(Variant::Variant(Box::new(value)).try_into_owned().unwrap())
            }
        }

        fn said(known: &[((&'static str, &'static str), Variant<'static>)]) -> [Option<bool>; 2] {
            let known = || -> Known {
                let owned = |value: &Variant| value.try_to_owned().unwrap();
                known
                    .iter()
                    .map(|(key, value)| (*key, owned(value)))
                    .collect()
            };
            let new = PrivateBus::start();
            let _portal = new.play(PORTAL, PATH, Portal(known()));
            let old = PrivateBus::start();
            let _old_portal = old.play(PORTAL, PATH, OldPortal(known()));
            [ask(new.bus()), ask(old.bus())]
        }

        #[test]
        fn the_desktops_wish_comes_first_and_gnomes_switch_after_it() {
            let wish = |wish: u32| (WISH, Variant::U32(wish));
            let gnome = |moves: bool| (GNOME, Variant::Bool(moves));
            for (known, answer) in [
                (vec![wish(1)], Some(true)),
                (vec![wish(0)], Some(false)),
                (vec![wish(7)], Some(false)),
                (vec![wish(0), gnome(false)], Some(false)),
                (vec![gnome(false)], Some(true)),
                (vec![gnome(true)], Some(false)),
                (
                    vec![(WISH, Variant::Str(Str::from("yes"))), gnome(false)],
                    Some(true),
                ),
                (vec![], None),
            ] {
                assert_eq!(said(&known), [answer, answer], "{known:?}");
            }
        }

        #[test]
        fn a_desktop_without_a_portal_says_nothing_and_one_that_is_silent_is_not_waited_for() {
            let bus = PrivateBus::start();
            assert_eq!(ask(bus.bus()), None);

            struct Silent;
            #[interface(name = "org.freedesktop.portal.Settings")]
            impl Silent {
                async fn read_one(&self, _of: &str, _key: &str) -> OwnedVariant {
                    std::future::pending().await
                }
            }
            let _silent = bus.play(PORTAL, PATH, Silent);
            let asked = Instant::now();
            assert_eq!(ask(bus.bus()), None);
            let took = asked.elapsed();
            assert!(
                took >= ANSWERS_WITHIN && took < 3 * ANSWERS_WITHIN,
                "{took:?}"
            );
        }
    }
}
