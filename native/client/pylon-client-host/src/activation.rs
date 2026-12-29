// Bringing the program's window forward with a token that another program was given for it: a second
// start of this one, the tray, or the notification service. GPUI takes such a token only from its
// own start, and asks for one of its own otherwise, which a compositor need not honour.

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
use windows as platform;

/// Asks the desktop to give `window` (GPUI's `Window`) the focus on the strength of `token`. False
/// when nothing was asked, and `Window::activate_window` is then what is left: there is no token,
/// this is no Wayland window, or the compositor does not know activation tokens. True does not say
/// that the window has the focus: the compositor judges the token, and tells nobody.
///
/// Call it on the main thread. It waits for one answer of the compositor.
#[must_use]
pub fn activate_with_token(
    window: &(impl HasWindowHandle + HasDisplayHandle),
    token: Option<&str>,
) -> bool {
    platform::activate_with_token(window, token)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::error::Error;

    use raw_window_handle::{
        HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle,
        WaylandWindowHandle,
    };
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        backend::{Backend, ObjectId},
        delegate_noop,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{wl_registry, wl_surface::WlSurface},
    };
    use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

    pub(super) fn activate_with_token(
        window: &(impl HasWindowHandle + HasDisplayHandle),
        token: Option<&str>,
    ) -> bool {
        // A string with a NUL cannot be sent.
        let Some(token) = token.filter(|token| !token.is_empty() && !token.contains('\0')) else {
            return false;
        };
        let (Ok(surface), Ok(display)) = (window.window_handle(), window.display_handle()) else {
            return false;
        };
        let (RawWindowHandle::Wayland(surface_of), RawDisplayHandle::Wayland(display_of)) =
            (surface.as_raw(), display.as_raw())
        else {
            return false;
        };
        // SAFETY: `surface` and `display` borrow the window's until the end of this function.
        match unsafe { activate(display_of, surface_of, token) } {
            Ok(()) => true,
            Err(err) => {
                tracing::info!(%err, "the window was not activated with the token");
                false
            }
        }
    }

    /// The registry's events come to a queue of this function's own, so the window's owner sees
    /// none of them, and what is for the owner stays in its queues.
    struct Asker;

    /// # Safety
    /// The display and the surface must be libwayland's, belong together, and stay alive for the
    /// call.
    unsafe fn activate(
        display: WaylandDisplayHandle,
        surface: WaylandWindowHandle,
        token: &str,
    ) -> Result<(), Box<dyn Error>> {
        // SAFETY: the caller keeps the display alive. A backend for a foreign display leaves it
        // open when it is dropped, and takes its own objects and queue away.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, events) = registry_queue_init::<Asker>(&connection)?;
        let activation: XdgActivationV1 = globals.bind(&events.handle(), 1..=1, ())?;
        // SAFETY: the caller keeps the surface alive.
        let id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast()) }?;
        activation.activate(token.to_owned(), &WlSurface::from_id(&connection, id)?);
        activation.destroy();
        connection.flush()?;
        Ok(())
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Asker {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    delegate_noop!(Asker: XdgActivationV1);
}

#[cfg(windows)]
mod windows {
    // Windows has no tokens. It lets a process take the foreground that had the user's last input,
    // or that another one which may passed the right to: a second start does, and Explorer for a
    // click on the tray icon. Refused, it flashes the taskbar button instead.

    use std::{ffi::c_void, thread};

    use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindowAsync},
    };

    pub(super) fn activate_with_token(
        window: &(impl HasWindowHandle + HasDisplayHandle),
        _token: Option<&str>,
    ) -> bool {
        let window = match window.window_handle().map(|handle| handle.as_raw()) {
            Ok(RawWindowHandle::Win32(window)) => window.hwnd.get(),
            _ => return false,
        };
        // On the window's own thread both calls would run its window procedure before they return,
        // and so GPUI's from inside the update that the caller is in.
        thread::Builder::new()
            .name("pylon-activate".into())
            .spawn(move || bring_forward(HWND(window as *mut c_void)))
            .is_ok()
    }

    fn bring_forward(window: HWND) {
        // SAFETY: none of them needs more than a number that was a window; for one that is gone
        // they fail.
        unsafe {
            if IsIconic(window).as_bool() && !ShowWindowAsync(window, SW_RESTORE).as_bool() {
                tracing::warn!("the window stays minimised");
            }
            if !SetForegroundWindow(window).as_bool() {
                tracing::info!("Windows did not let the window come to the front");
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{os::unix::net::UnixStream, ptr::NonNull};

    use raw_window_handle::{
        DisplayHandle, HandleError, WaylandDisplayHandle, WaylandWindowHandle, WindowHandle,
        XlibDisplayHandle, XlibWindowHandle,
    };
    use wayland_client::{
        Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
        protocol::{
            wl_callback::{self, WlCallback},
            wl_compositor::WlCompositor,
            wl_registry::{self, WlRegistry},
            wl_surface::WlSurface,
        },
    };

    use super::*;
    use crate::{
        idle::test_compositor::{Asked, Compositor},
        notifications::private_bus::expect,
    };

    /// What GPUI is here: the owner of the connection and of a window's surface.
    struct Owner {
        connection: Connection,
        queue: EventQueue<Seen>,
        seen: Seen,
        surface: WlSurface,
    }

    #[derive(Default)]
    struct Seen {
        compositor: Option<WlCompositor>,
        globals: usize,
        answers: usize,
    }

    impl Dispatch<WlRegistry, ()> for Seen {
        fn event(
            seen: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            queue: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name, interface, ..
            } = event
            {
                seen.globals += 1;
                if interface == "wl_compositor" {
                    seen.compositor = Some(registry.bind(name, 1, queue, ()));
                }
            }
        }
    }

    impl Dispatch<WlCallback, ()> for Seen {
        fn event(
            seen: &mut Self,
            _: &WlCallback,
            _: wl_callback::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            seen.answers += 1;
        }
    }

    delegate_noop!(Seen: WlCompositor);
    delegate_noop!(Seen: ignore WlSurface);

    impl Owner {
        fn on(compositor: &Compositor) -> Self {
            let stream = UnixStream::connect(&compositor.socket).unwrap();
            let connection = Connection::from_socket(stream).unwrap();
            let mut queue = connection.new_event_queue();
            let handle = queue.handle();
            connection.display().get_registry(&handle, ());
            let mut seen = Seen::default();
            queue.roundtrip(&mut seen).unwrap();
            let surface = seen
                .compositor
                .as_ref()
                .unwrap()
                .create_surface(&handle, ());
            Self {
                connection,
                queue,
                seen,
                surface,
            }
        }
    }

    impl HasWindowHandle for Owner {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let surface = NonNull::new(self.surface.id().as_ptr()).unwrap();
            // SAFETY: the surface lives as long as the borrow of its owner.
            Ok(
                unsafe {
                    WindowHandle::borrow_raw(WaylandWindowHandle::new(surface.cast()).into())
                },
            )
        }
    }

    impl HasDisplayHandle for Owner {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            let display = NonNull::new(self.connection.backend().display_ptr()).unwrap();
            // SAFETY: the display lives as long as the borrow of its owner.
            Ok(unsafe {
                DisplayHandle::borrow_raw(WaylandDisplayHandle::new(display.cast()).into())
            })
        }
    }

    /// Everything asked for so far: the compositor answers in order, so all of it has arrived.
    fn asked(owner: &mut Owner, compositor: &Compositor) -> Vec<Asked> {
        owner.queue.roundtrip(&mut owner.seen).unwrap();
        compositor.asked.try_iter().collect()
    }

    #[test]
    fn the_token_and_the_windows_surface_go_to_the_compositor_and_the_owner_notices_nothing() {
        let compositor = Compositor::start(&[(1, "wl_compositor", 6), (2, "xdg_activation_v1", 1)]);
        let mut owner = Owner::on(&compositor);
        asked(&mut owner, &compositor);
        let globals = owner.seen.globals;

        // An answer for the owner that is on its way while the window is activated.
        owner.connection.display().sync(&owner.queue.handle(), ());
        owner.connection.flush().unwrap();
        assert!(activate_with_token(&owner, Some("a token")));

        let Asked::Bound {
            interface,
            id: activation,
        } = expect(&compositor.asked)
        else {
            panic!("something else than a global was asked for");
        };
        assert_eq!(interface, "xdg_activation_v1");
        let Asked::Request {
            object,
            request,
            body,
        } = expect(&compositor.asked)
        else {
            panic!("another global was asked for");
        };
        assert_eq!(
            (object, request),
            (activation, 2),
            "xdg_activation_v1.activate"
        );
        let surface = owner.surface.id().protocol_id();
        let wanted = [
            &8u32.to_ne_bytes()[..],
            b"a token\0",
            &surface.to_ne_bytes(),
        ]
        .concat();
        assert_eq!(body, wanted);

        // The owner's answer came in with the function's own events and waits in its queue.
        assert_eq!(owner.seen.answers, 0);
        owner.queue.dispatch_pending(&mut owner.seen).unwrap();
        assert_eq!(owner.seen.answers, 1);
        // Its registry told it of nothing new, and its connection and surface go on working.
        assert_eq!(owner.seen.globals, globals);
        assert!(activate_with_token(&owner, Some("another")));
        owner.surface.commit();
        let last = asked(&mut owner, &compositor).pop();
        assert!(
            matches!(last, Some(Asked::Request { object, request: 6, .. }) if object == surface),
            "{last:?}"
        );
    }

    #[test]
    fn a_compositor_without_activation_is_left_for_the_callers_own_way() {
        let compositor = Compositor::start(&[(1, "wl_compositor", 6)]);
        let mut owner = Owner::on(&compositor);
        assert!(!activate_with_token(&owner, Some("token")));
        // Only the owner's own compositor was bound, and its connection still works.
        let asked = asked(&mut owner, &compositor);
        let bound = asked.iter().filter(|a| matches!(a, Asked::Bound { .. }));
        assert_eq!(bound.count(), 1, "{asked:?}");
    }

    #[test]
    fn without_a_usable_token_the_compositor_is_asked_for_nothing() {
        let compositor = Compositor::start(&[(1, "wl_compositor", 6), (2, "xdg_activation_v1", 1)]);
        let mut owner = Owner::on(&compositor);
        asked(&mut owner, &compositor);
        for token in [None, Some(""), Some("a\0b")] {
            assert!(!activate_with_token(&owner, token));
        }
        assert!(asked(&mut owner, &compositor).is_empty());
    }

    #[test]
    fn a_window_of_another_window_system_is_left_alone() {
        struct X11;
        impl HasWindowHandle for X11 {
            fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
                // SAFETY: an X11 window is a number, and nothing reads what it names.
                Ok(unsafe { WindowHandle::borrow_raw(XlibWindowHandle::new(1).into()) })
            }
        }
        impl HasDisplayHandle for X11 {
            fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
                // SAFETY: it holds no pointer.
                Ok(unsafe { DisplayHandle::borrow_raw(XlibDisplayHandle::new(None, 0).into()) })
            }
        }
        assert!(!activate_with_token(&X11, Some("token")));
    }
}
