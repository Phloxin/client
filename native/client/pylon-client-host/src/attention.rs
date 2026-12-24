// What the desktop shows on the program's own icon while something waits for the user: the unread
// count, and on Windows a flashing taskbar button.

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
use windows as platform;

/// The most that is shown.
const COUNT_MAX: u32 = 9999;

/// The count and the flashing, both gone when this is dropped.
pub struct Attention {
    platform: platform::Attention,
    unread: u32,
    flashing: bool,
}

impl Attention {
    /// `window` is the main window. Linux needs none; Windows hangs both on its taskbar button.
    pub fn start(window: Option<raw_window_handle::RawWindowHandle>) -> Self {
        Self::with(platform::Attention::start(window))
    }

    fn with(platform: platform::Attention) -> Self {
        Self {
            platform,
            unread: 0,
            flashing: false,
        }
    }

    /// Conversations with something unread. None is shown for 0.
    pub fn set_unread(&mut self, count: u32) {
        let count = count.min(COUNT_MAX);
        if self.unread != count {
            self.unread = count;
            self.platform.set_unread(count);
        }
    }

    /// Whether the taskbar button flashes. What it flashes for, and until when, is the caller's to
    /// know. Wayland has no such thing, so there it does nothing.
    pub fn set_flashing(&mut self, flashing: bool) {
        if self.flashing != flashing {
            self.flashing = flashing;
            self.platform.set_flashing(flashing);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    // `com.canonical.Unity.LauncherEntry`: a signal that docks (Plasma's task manager, Dash to
    // Dock, Unity) match to the installed program by the name of its `.desktop` file.

    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    use zbus::{OwnedVariant, interface, object_server::SignalEmitter};

    use crate::{
        notifications::session_bus::{Bus, Commands, Service},
        program::APP_ID,
    };

    pub(super) const PATH: &str = "/com/canonical/unity/launcherentry/pylon";

    pub(super) struct Attention(Service<u32>);

    impl Attention {
        pub(super) fn start(_window: Option<raw_window_handle::RawWindowHandle>) -> Self {
            Self::start_on(Bus::Session)
        }

        pub(super) fn start_on(bus: Bus) -> Self {
            Self(Service::spawn("pylon-dock", move |counts| async move {
                if let Err(err) = run(bus, counts).await {
                    tracing::info!(%err, "no unread count on the dock");
                }
            }))
        }

        pub(super) fn set_unread(&self, count: u32) {
            self.0.send(count);
        }

        pub(super) fn set_flashing(&self, _flashing: bool) {}
    }

    async fn run(bus: Bus, counts: Commands<u32>) -> zbus::Result<()> {
        let shown = Arc::new(Mutex::new(0));
        let connection = bus
            .builder()
            .serve_at(PATH, Entry(Arc::clone(&shown)))
            .build()
            .await?;
        let dock = SignalEmitter::new(&connection, PATH)?;
        while let Some(count) = counts.next().await {
            *shown.lock().unwrap() = count;
            Entry::update(&dock, &uri(), properties(count)).await?;
        }
        if *shown.lock().unwrap() > 0 {
            Entry::update(&dock, &uri(), properties(0)).await?;
        }
        Ok(())
    }

    pub(super) fn uri() -> String {
        format!("application://{APP_ID}.desktop")
    }

    fn properties(count: u32) -> HashMap<&'static str, OwnedVariant> {
        HashMap::from([
            ("count", i64::from(count).into()),
            ("count-visible", (count > 0).into()),
        ])
    }

    struct Entry(Arc<Mutex<u32>>);

    #[interface(name = "com.canonical.Unity.LauncherEntry")]
    impl Entry {
        /// For a dock that starts after the count was sent.
        fn query(&self) -> (String, HashMap<&'static str, OwnedVariant>) {
            (uri(), properties(*self.0.lock().unwrap()))
        }

        #[zbus(signal)]
        async fn update(
            emitter: &SignalEmitter<'_>,
            uri: &str,
            properties: HashMap<&str, OwnedVariant>,
        ) -> zbus::Result<()>;
    }
}

#[cfg(windows)]
pub(crate) mod windows {
    // The count is a small picture over the window's taskbar button. Explorer draws it and can take
    // its time to answer, so it is asked on a thread. A button that is made anew, by a restarted
    // Explorer or for a window that is shown at last, has no picture: the window gets a message
    // then, and is listened to for it.

    use std::{
        cell::{Cell, RefCell},
        ffi::c_void,
        sync::{Arc, mpsc},
        thread,
        time::Duration,
    };

    use raw_window_handle::RawWindowHandle;
    use windows::{
        Win32::{
            Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, WPARAM},
            Graphics::Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection,
                DIB_RGB_COLORS, HBITMAP,
            },
            System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            UI::{
                Shell::{
                    DefSubclassProc, ITaskbarList3, RemoveWindowSubclass, SetWindowSubclass,
                    TaskbarList,
                },
                WindowsAndMessaging::{
                    ChangeWindowMessageFilterEx, CreateIconIndirect, FLASHW_ALL, FLASHW_STOP,
                    FLASHW_TIMERNOFG, FLASHWINFO, FLASHWINFO_FLAGS, FlashWindowEx, HICON, ICONINFO,
                    MSGFLT_ALLOW, RegisterWindowMessageW, WM_NCDESTROY,
                },
            },
        },
        core::{Error, HSTRING, Owned, Result, w},
    };

    /// Width and height of the pictures here.
    const SIZE: usize = 32;
    type Rgba = [u8; SIZE * SIZE * 4];

    /// How long dropping it waits for the count to be gone.
    const GONE_WITHIN: Duration = Duration::from_millis(500);
    /// Tells our listening to the window from anybody else's.
    const LISTENER_ID: usize = 0x5079_6c6f;

    /// Belongs to the window's thread, and as it holds an `HWND` it cannot leave it.
    pub(super) struct Attention {
        window: Option<Window>,
    }

    struct Window {
        window: HWND,
        flashing: Cell<bool>,
        count: mpsc::Sender<Count>,
        /// Its other end closes with the thread that shows the count.
        ended: mpsc::Receiver<()>,
        listener: Option<Arc<Listener>>,
    }

    enum Count {
        Is(u32),
        /// The button is a new one, without the count.
        Again,
        Gone,
    }

    impl Attention {
        pub(super) fn start(window: Option<RawWindowHandle>) -> Self {
            let window = match window {
                Some(RawWindowHandle::Win32(window)) => HWND(window.hwnd.get() as *mut c_void),
                _ => {
                    tracing::info!("no unread count and no flashing without a window");
                    return Self { window: None };
                }
            };
            let button = window.0 as isize;
            Self::start_on(window, move |counts| {
                if let Err(err) = show_counts(HWND(button as *mut c_void), counts) {
                    tracing::warn!(%err, "no unread count on the taskbar");
                }
            })
        }

        fn start_on(
            window: HWND,
            show: impl FnOnce(&mpsc::Receiver<Count>) + Send + 'static,
        ) -> Self {
            let (count, counts) = mpsc::channel();
            let (alive, ended) = mpsc::channel();
            let started = thread::Builder::new()
                .name("pylon-taskbar".into())
                .spawn(move || {
                    let _alive = alive;
                    show(&counts);
                });
            if let Err(err) = started {
                tracing::warn!(%err, "no thread for the unread count");
            }
            let listener = Listener::start(window, count.clone());
            Self {
                window: Some(Window {
                    window,
                    flashing: Cell::new(false),
                    count,
                    ended,
                    listener,
                }),
            }
        }

        pub(super) fn set_unread(&self, count: u32) {
            if let Some(window) = &self.window {
                let _ = window.count.send(Count::Is(count));
            }
        }

        pub(super) fn set_flashing(&self, flashing: bool) {
            if let Some(window) = &self.window {
                window.flash(flashing);
            }
        }
    }

    impl Window {
        fn flash(&self, flashing: bool) {
            self.flashing.set(flashing);
            let info = FLASHWINFO {
                cbSize: size_of::<FLASHWINFO>() as u32,
                hwnd: self.window,
                dwFlags: if flashing {
                    // Until the window is in front.
                    FLASHWINFO_FLAGS(FLASHW_ALL.0 | FLASHW_TIMERNOFG.0)
                } else {
                    FLASHW_STOP
                },
                uCount: 0,
                dwTimeout: 0,
            };
            // What it returns is how the window looked before, and no error.
            // SAFETY: `info` says its own size. A window that is gone does not flash.
            let _ = unsafe { FlashWindowEx(&info) };
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            if self.flashing.get() {
                self.flash(false);
            }
            if let Some(listener) = self.listener.take() {
                Listener::stop(self.window, &listener);
            }
            let _ = self.count.send(Count::Gone);
            let _ = self.ended.recv_timeout(GONE_WITHIN);
        }
    }

    /// Hears the window's messages before its own procedure does, and passes all of them on.
    struct Listener {
        button_created: u32,
        count: mpsc::Sender<Count>,
    }

    impl Listener {
        fn start(window: HWND, count: mpsc::Sender<Count>) -> Option<Arc<Self>> {
            // SAFETY: the name is a constant that ends in 0.
            let button_created = unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) };
            let listener = Arc::new(Self {
                button_created,
                count,
            });
            let held = Arc::into_raw(Arc::clone(&listener));
            // SAFETY: `held` stays counted until `heard` has been taken off the window again.
            let listens = button_created != 0
                && unsafe { SetWindowSubclass(window, Some(heard), LISTENER_ID, held as usize) }
                    .as_bool();
            if !listens {
                tracing::warn!("a new taskbar button will be without the unread count");
                // SAFETY: nothing took it.
                drop(unsafe { Arc::from_raw(held) });
                return None;
            }
            let_explorer_send(window, button_created);
            Some(listener)
        }

        fn stop(window: HWND, listener: &Arc<Self>) {
            // SAFETY: `Attention` does not leave the window's thread, so `heard` is not at work. It
            // fails for a window that is gone, and that one gave `held` back already.
            unsafe {
                if RemoveWindowSubclass(window, Some(heard), LISTENER_ID).as_bool() {
                    drop(Arc::from_raw(Arc::as_ptr(listener)));
                }
            }
        }
    }

    unsafe extern "system" fn heard(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        listener: usize,
    ) -> LRESULT {
        let listener = listener as *const Listener;
        if message == WM_NCDESTROY {
            // SAFETY: the window's last message, on its thread: `held` is given back once.
            unsafe {
                if RemoveWindowSubclass(window, Some(heard), LISTENER_ID).as_bool() {
                    drop(Arc::from_raw(listener));
                }
            }
        } else {
            // SAFETY: `held` is counted for as long as this is on the window.
            let listener = unsafe { &*listener };
            if message == listener.button_created {
                let _ = listener.count.send(Count::Again);
            }
        }
        // SAFETY: what the system passed in, passed on.
        unsafe { DefSubclassProc(window, message, wparam, lparam) }
    }

    /// Explorer's `message` reaches `window` also when this program runs as administrator.
    pub(crate) fn let_explorer_send(window: HWND, message: u32) {
        // SAFETY: the window is the caller's, and nothing is asked back.
        if let Err(err) =
            unsafe { ChangeWindowMessageFilterEx(window, message, MSGFLT_ALLOW, None) }
        {
            tracing::debug!(%err, "a message from Explorer may not arrive");
        }
    }

    fn show_counts(window: HWND, counts: &mpsc::Receiver<Count>) -> Result<()> {
        let button = Button::of(window)?;
        follow(counts, |count| button.show(count));
        Ok(())
    }

    /// The window's button, as this thread asks Explorer for it.
    struct Button {
        window: HWND,
        taskbar: ITaskbarList3,
        /// Kept while it is on the button.
        shown: RefCell<Option<Icon>>,
        /// After `taskbar`, since fields are dropped in their order.
        _com: Com,
    }

    struct Com;

    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: the other half of the `CoInitializeEx` that came before it.
            unsafe { CoUninitialize() };
        }
    }

    impl Button {
        fn of(window: HWND) -> Result<Self> {
            // SAFETY: what is made on this thread stays on it, and is dropped before `com`.
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
                let com = Com;
                let taskbar: ITaskbarList3 =
                    CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
                taskbar.HrInit()?;
                Ok(Self {
                    window,
                    taskbar,
                    shown: RefCell::new(None),
                    _com: com,
                })
            }
        }

        fn show(&self, count: u32) -> Result<()> {
            let icon = badge(count)
                .map(|picture| Icon::new(&picture))
                .transpose()?;
            let handle = icon.as_ref().map(Icon::handle).unwrap_or_default();
            let text = HSTRING::from(match count {
                0 => String::new(),
                count => format!("{count} unread"),
            });
            // SAFETY: the icon and the text outlive the call.
            unsafe { self.taskbar.SetOverlayIcon(self.window, handle, &text) }?;
            self.shown.replace(icon);
            Ok(())
        }
    }

    /// Has `show` called with each count, again when there is a new button, and at the end with 0.
    fn follow(counts: &mpsc::Receiver<Count>, mut show: impl FnMut(u32) -> Result<()>) {
        let mut show = |count| {
            if let Err(err) = show(count) {
                // A window without a button for now is among the reasons.
                tracing::debug!(%err, count, "the unread count was not shown");
            }
        };
        let mut now = 0;
        for count in counts {
            match count {
                Count::Is(count) => {
                    now = count;
                    show(now);
                }
                Count::Again if now > 0 => show(now),
                Count::Again => {}
                Count::Gone => break,
            }
        }
        if now > 0 {
            show(0);
        }
    }

    /// An icon of the system's, made from pixels.
    pub(crate) struct Icon(Owned<HICON>);

    impl Icon {
        /// Rows from the top, 4 bytes a pixel: red, green, blue, alpha, not premultiplied.
        pub(crate) fn new(rgba: &Rgba) -> Result<Self> {
            let side = SIZE as i32;
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: side,
                    // Negative: the first row is the top one.
                    biHeight: -side,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: a 32-bit bitmap of `SIZE` by `SIZE` has as many bytes as `rgba`, and nobody
            // else has it yet. The system copies both bitmaps into the icon.
            unsafe {
                let mut pixels = std::ptr::null_mut();
                let colour: HBITMAP =
                    CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0)?;
                let colour = Owned::new(colour);
                if pixels.is_null() {
                    return Err(E_INVALIDARG.into());
                }
                let pixels = std::slice::from_raw_parts_mut(pixels.cast::<u8>(), rgba.len());
                for (to, from) in pixels
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(rgba.as_chunks::<4>().0)
                {
                    *to = [from[2], from[1], from[0], from[3]];
                }
                // The older form of transparency, which the alpha channel replaces: 1 bit a pixel.
                let mask = [0_u8; SIZE * SIZE / 8];
                let mask = CreateBitmap(side, side, 1, 1, Some(mask.as_ptr().cast()));
                if mask.is_invalid() {
                    return Err(Error::from_thread());
                }
                let mask = Owned::new(mask);
                let icon = CreateIconIndirect(&ICONINFO {
                    fIcon: true.into(),
                    hbmMask: *mask,
                    hbmColor: *colour,
                    ..Default::default()
                })?;
                Ok(Self(Owned::new(icon)))
            }
        }

        pub(crate) fn handle(&self) -> HICON {
            *self.0
        }
    }

    /// The count as a picture: a red disc with a white 1 to 9, or 9+. None for 0.
    fn badge(count: u32) -> Option<Box<Rgba>> {
        const RED: [f32; 3] = [237.0, 66.0, 69.0];
        const WHITE: f32 = 255.0;
        let middle = SIZE as f32 / 2.0;
        // Each sign with its left edge, all with the height and half the width of the strokes.
        let (signs, height, stroke): (&[&[Stroke]], f32, f32) = match count {
            0 => return None,
            1..=9 => (&[DIGITS[count as usize - 1]], 14.5, 2.1),
            _ => (&[DIGITS[8], PLUS], 11.0, 1.7),
        };
        let gap = 2.0 * stroke + 1.2;
        let widths = signs.iter().map(|sign| width(sign) * height);
        let mut left = middle - (widths.sum::<f32>() + gap * (signs.len() - 1) as f32) / 2.0;
        let mut lines = Vec::new();
        for sign in signs {
            for stroke in *sign {
                let points: Vec<_> = stroke
                    .points()
                    .into_iter()
                    .map(|(x, y)| (left + x * height, middle + (y - 0.5) * height))
                    .collect();
                lines.extend(points.windows(2).map(|ends| (ends[0], ends[1])));
            }
            left += width(sign) * height + gap;
        }

        let mut picture = Box::new([0; SIZE * SIZE * 4]);
        for (n, pixel) in picture.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let at = ((n % SIZE) as f32 + 0.5, (n / SIZE) as f32 + 0.5);
            let disc = covered(middle, (at.0 - middle).hypot(at.1 - middle));
            let to_line = lines
                .iter()
                .map(|line| distance(at, *line))
                .fold(f32::INFINITY, f32::min);
            let sign = covered(stroke, to_line);
            for (to, red) in pixel.iter_mut().zip(RED) {
                *to = (red + (WHITE - red) * sign).round() as u8;
            }
            pixel[3] = (disc * 255.0).round() as u8;
        }
        Some(picture)
    }

    /// How much of a pixel lies within `radius`, its middle being `distance` away.
    fn covered(radius: f32, distance: f32) -> f32 {
        (radius - distance + 0.5).clamp(0.0, 1.0)
    }

    fn distance(at: (f32, f32), (from, to): ((f32, f32), (f32, f32))) -> f32 {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let along = ((at.0 - from.0) * dx + (at.1 - from.1) * dy) / (dx * dx + dy * dy);
        let along = along.clamp(0.0, 1.0);
        (at.0 - from.0 - along * dx).hypot(at.1 - from.1 - along * dy)
    }

    /// The middle of a pen's stroke, in heights of the sign: x from its left edge, y from its top.
    enum Stroke {
        Line((f32, f32), (f32, f32)),
        /// Around a point with a radius across and one down, from one angle to another: 0 is to
        /// the right and 90 down.
        Arc((f32, f32), (f32, f32), (f32, f32)),
    }
    use Stroke::{Arc as Curve, Line};

    const DIGITS: [&[Stroke]; 9] = [
        &[Line((0.0, 0.24), (0.3, 0.0)), Line((0.3, 0.0), (0.3, 1.0))],
        &[
            Curve((0.28, 0.28), (0.28, 0.28), (190.0, 397.0)),
            Line((0.504, 0.449), (0.0, 1.0)),
            Line((0.0, 1.0), (0.57, 1.0)),
        ],
        &[
            Curve((0.27, 0.24), (0.26, 0.24), (200.0, 450.0)),
            Curve((0.27, 0.74), (0.29, 0.26), (270.0, 520.0)),
        ],
        &[
            Line((0.45, 0.0), (0.0, 0.68)),
            Line((0.0, 0.68), (0.62, 0.68)),
            Line((0.45, 0.0), (0.45, 1.0)),
        ],
        &[
            Line((0.52, 0.0), (0.09, 0.0)),
            Line((0.09, 0.0), (0.04, 0.48)),
            Curve((0.27, 0.68), (0.29, 0.32), (218.0, 510.0)),
        ],
        &[
            Curve((0.29, 0.7), (0.29, 0.3), (0.0, 360.0)),
            Line((0.44, 0.0), (0.04, 0.58)),
        ],
        &[Line((0.0, 0.0), (0.56, 0.0)), Line((0.56, 0.0), (0.2, 1.0))],
        &[
            Curve((0.28, 0.24), (0.24, 0.24), (0.0, 360.0)),
            Curve((0.28, 0.74), (0.28, 0.26), (0.0, 360.0)),
        ],
        &[
            Curve((0.29, 0.3), (0.29, 0.3), (0.0, 360.0)),
            Line((0.54, 0.42), (0.14, 1.0)),
        ],
    ];
    const PLUS: &[Stroke] = &[
        Line((0.0, 0.5), (0.5, 0.5)),
        Line((0.25, 0.25), (0.25, 0.75)),
    ];

    impl Stroke {
        fn points(&self) -> Vec<(f32, f32)> {
            const PARTS: u16 = 24;
            match *self {
                Line(from, to) => vec![from, to],
                Curve(middle, radius, (from, to)) => (0..=PARTS)
                    .map(|n| {
                        let part = f32::from(n) / f32::from(PARTS);
                        let (down, across) = (from + (to - from) * part).to_radians().sin_cos();
                        (middle.0 + radius.0 * across, middle.1 + radius.1 * down)
                    })
                    .collect(),
            }
        }
    }

    /// Of the sign, in its heights.
    fn width(sign: &[Stroke]) -> f32 {
        let points = sign.iter().flat_map(Stroke::points);
        points.map(|(x, _)| x).fold(0.0, f32::max)
    }

    /// What tests of windows, the taskbar and the foreground need of the desktop.
    #[cfg(test)]
    pub(crate) mod desktop {
        use std::{
            cell::RefCell,
            io::Write,
            num::NonZeroIsize,
            sync::{Mutex, MutexGuard, PoisonError, mpsc},
            thread,
            time::{Duration, Instant},
        };

        use raw_window_handle::{
            DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
            Win32WindowHandle, WindowHandle,
        };
        use windows::{
            Win32::{
                Foundation::{HWND, LPARAM, LRESULT, WPARAM},
                UI::{
                    Input::KeyboardAndMouse::{
                        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
                    },
                    WindowsAndMessaging::{
                        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                        FindWindowW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, WINDOW_EX_STYLE,
                        WNDCLASSW, WS_OVERLAPPEDWINDOW,
                    },
                },
            },
            core::{HSTRING, w},
        };

        const WAIT: Duration = Duration::from_secs(5);

        /// The desktop for one test at a time. None, and a line that says so, where this process
        /// is in no session with a taskbar, as under a service.
        pub(crate) fn turn(test: &str) -> Option<MutexGuard<'static, ()>> {
            static TURN: Mutex<()> = Mutex::new(());
            let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
            if unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.is_err() {
                skipped(test, "no taskbar in this session");
                return None;
            }
            Some(turn)
        }

        /// Seen also when the test's output is not.
        pub(crate) fn skipped(test: &str, why: &str) {
            let _ = writeln!(std::io::stderr(), "skipped: {test}: {why}");
        }

        /// The next message, which must come within 5 s.
        pub(crate) fn expect<T>(receiver: &mpsc::Receiver<T>) -> T {
            receiver
                .recv_timeout(WAIT)
                .expect("nothing came within 5 s")
        }

        /// Waits until `done`, 5 s at most, while this thread's windows go on.
        pub(crate) fn until(what: &str, mut done: impl FnMut() -> bool) {
            let deadline = Instant::now() + WAIT;
            loop {
                let mut message = MSG::default();
                while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&message) };
                }
                if done() {
                    return;
                }
                assert!(Instant::now() < deadline, "not within 5 s: {what}");
                thread::sleep(Duration::from_millis(5));
            }
        }

        /// A move of the mouse by nothing: an input like any other to Windows, and the pointer
        /// stays where it is.
        pub(crate) fn make_an_input_up() {
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: MOUSEEVENTF_MOVE,
                        ..Default::default()
                    },
                },
            };
            let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
            assert_eq!(sent, 1);
        }

        thread_local! {
            static HEARD: RefCell<Vec<(u32, usize, isize)>> = const { RefCell::new(Vec::new()) };
        }

        /// Every message that this thread's `TestWindow`s got, since it was asked last.
        pub(crate) fn heard() -> Vec<(u32, usize, isize)> {
            HEARD.take()
        }

        unsafe extern "system" fn procedure(
            window: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            HEARD.with_borrow_mut(|heard| heard.push((message, wparam.0, lparam.0)));
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }

        /// A window with a title bar, not shown yet.
        pub(crate) struct TestWindow(pub(crate) HWND);

        impl TestWindow {
            pub(crate) fn new(title: &str) -> Self {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(procedure),
                    lpszClassName: w!("PylonTest"),
                    ..Default::default()
                };
                // It fails from the second time on, when the class is there.
                unsafe { RegisterClassW(&class) };
                let title = HSTRING::from(title);
                let window = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        class.lpszClassName,
                        &title,
                        WS_OVERLAPPEDWINDOW,
                        100,
                        100,
                        400,
                        200,
                        None,
                        None,
                        None,
                        None,
                    )
                };
                Self(window.unwrap())
            }

            pub(crate) fn handle(&self) -> Handle {
                Handle(NonZeroIsize::new(self.0.0 as isize).unwrap())
            }
        }

        impl Drop for TestWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        /// A window as GPUI's gives itself out, for any thread.
        #[derive(Clone, Copy)]
        pub(crate) struct Handle(NonZeroIsize);

        impl Handle {
            pub(crate) fn raw(self) -> RawWindowHandle {
                RawWindowHandle::Win32(Win32WindowHandle::new(self.0))
            }
        }

        impl HasWindowHandle for Handle {
            fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
                // SAFETY: Windows checks the number at each use.
                Ok(unsafe { WindowHandle::borrow_raw(self.raw()) })
            }
        }

        impl HasDisplayHandle for Handle {
            fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
                Ok(DisplayHandle::windows())
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Mutex;

        use windows::Win32::{
            Graphics::Gdi::{GetDC, GetDIBits, ReleaseDC},
            UI::WindowsAndMessaging::{
                DestroyWindow, GetIconInfo, RegisterShellHookWindow, SW_SHOWMINNOACTIVE,
                SendMessageW, ShowWindow,
            },
        };

        use super::{
            desktop::{TestWindow, expect, heard, until},
            *,
        };

        fn pixel(picture: &Rgba, x: usize, y: usize) -> [u8; 4] {
            let at = (y * SIZE + x) * 4;
            picture[at..at + 4].try_into().unwrap()
        }

        const RED: [u8; 4] = [237, 66, 69, 255];
        const WHITE: [u8; 4] = [255; 4];

        /// The picture's lines in text, white as `#`, for the pixels that are more white than red.
        fn sign(picture: &Rgba) -> Vec<String> {
            let line = |y| {
                (0..SIZE).map(move |x| {
                    if pixel(picture, x, y)[1] > 160 {
                        '#'
                    } else {
                        '.'
                    }
                })
            };
            (0..SIZE).map(|y| line(y).collect()).collect()
        }

        #[test]
        fn a_count_is_a_red_disc_with_its_number_in_white_and_none_is_no_picture() {
            assert!(badge(0).is_none());
            for count in 1..=10 {
                let picture = badge(count).unwrap();
                let end = SIZE - 1;
                for (x, y) in [(0, 0), (end, 0), (0, end), (end, end)] {
                    assert_eq!(pixel(&picture, x, y)[3], 0, "{count}");
                }
                for (x, y) in [(16, 1), (16, end - 1), (1, 16), (end - 1, 16)] {
                    assert_eq!(pixel(&picture, x, y), RED, "{count}");
                }
            }

            // The upright of the 1, and nothing where the others have their left side.
            let one = badge(1).unwrap();
            for y in 10..=22 {
                assert_eq!(pixel(&one, 17, y), WHITE);
                assert_eq!(pixel(&one, 10, y), RED);
            }
            // The 9 is closed above, open on the left below, and red inside its ring.
            let nine = badge(9).unwrap();
            assert_eq!(pixel(&nine, 15, 8), WHITE);
            assert_eq!(pixel(&nine, 15, 13), RED);
            assert_eq!(pixel(&nine, 11, 13), WHITE);
            assert_eq!(pixel(&nine, 11, 20), RED);
            // From 10 on it is a smaller 9 with a plus on its right.
            let more = badge(10).unwrap();
            assert_eq!(pixel(&more, 23, 16), WHITE);
            assert_eq!(pixel(&more, 23, 11), RED);
            assert_eq!(pixel(&nine, 23, 16), RED);
            assert_eq!(badge(9_999), badge(10));
        }

        #[test]
        fn each_number_looks_different_and_lies_in_the_middle() {
            let signs: Vec<_> = (1..=10).map(|count| sign(&badge(count).unwrap())).collect();
            for (n, sign) in signs.iter().enumerate() {
                assert!(!signs[n + 1..].contains(sign), "{}", n + 1);
                let rows: Vec<_> = (0..SIZE).filter(|y| sign[*y].contains('#')).collect();
                let columns: Vec<_> = (0..SIZE)
                    .filter(|x| sign.iter().any(|row| row.as_bytes()[*x] == b'#'))
                    .collect();
                for places in [rows, columns] {
                    let free = (places[0], SIZE - 1 - places[places.len() - 1]);
                    assert!(free.0.abs_diff(free.1) <= 1, "{}: {free:?}", n + 1);
                }
            }
        }

        #[test]
        fn an_icon_has_the_pixels_it_was_made_from() {
            let picture = badge(3).unwrap();
            let icon = Icon::new(&picture).unwrap();
            let mut info = ICONINFO::default();
            unsafe { GetIconInfo(icon.handle(), &mut info) }.unwrap();
            let (colour, _mask) = unsafe { (Owned::new(info.hbmColor), Owned::new(info.hbmMask)) };
            let mut format = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: SIZE as i32,
                    biHeight: -(SIZE as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut read = [0_u8; SIZE * SIZE * 4];
            let rows = unsafe {
                let screen = GetDC(None);
                let rows = GetDIBits(
                    screen,
                    *colour,
                    0,
                    SIZE as u32,
                    Some(read.as_mut_ptr().cast()),
                    &mut format,
                    DIB_RGB_COLORS,
                );
                ReleaseDC(None, screen);
                rows
            };
            assert_eq!(rows, SIZE as i32);
            for pixel in read.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            assert!(read == *picture);
        }

        /// The counts that would be shown on the button.
        fn start(window: &TestWindow) -> (Attention, mpsc::Receiver<u32>) {
            let (tx, shown) = mpsc::channel();
            let tx = Mutex::new(tx);
            let attention = Attention::start_on(window.0, move |counts| {
                follow(counts, |count| {
                    let _ = tx.lock().unwrap().send(count);
                    Ok(())
                });
            });
            (attention, shown)
        }

        #[test]
        fn a_new_button_gets_the_count_again_and_the_count_goes_with_the_program() {
            let window = TestWindow::new("Pylon test");
            let created = unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) };
            let new_button = || unsafe { SendMessageW(window.0, created, None, None) };
            let (attention, shown) = start(&window);
            // Nothing to show on it yet.
            new_button();
            attention.set_unread(3);
            assert_eq!(expect(&shown), 3);
            new_button();
            assert_eq!(expect(&shown), 3);
            // The window hears it too.
            assert_eq!(heard().iter().filter(|(m, ..)| *m == created).count(), 2);
            attention.set_unread(0);
            assert_eq!(expect(&shown), 0);
            attention.set_unread(12);
            assert_eq!(expect(&shown), 12);
            drop(attention);
            assert_eq!(expect(&shown), 0);
            assert_eq!(shown.recv(), Err(mpsc::RecvError));
            new_button();
        }

        #[test]
        fn a_window_that_goes_first_takes_its_listener_with_it() {
            let window = TestWindow::new("Pylon test");
            let (attention, shown) = start(&window);
            let listener = attention.window.as_ref().unwrap().listener.clone().unwrap();
            assert_eq!(Arc::strong_count(&listener), 3);
            unsafe { DestroyWindow(window.0) }.unwrap();
            assert_eq!(Arc::strong_count(&listener), 2);
            drop(attention);
            assert_eq!(Arc::strong_count(&listener), 1);
            assert_eq!(shown.recv(), Err(mpsc::RecvError));
        }

        #[test]
        fn without_a_window_nothing_happens() {
            let attention = Attention::start(None);
            attention.set_unread(1);
            attention.set_flashing(true);
        }

        #[test]
        fn the_taskbar_takes_each_count_for_a_windows_button_and_flashes_it() {
            // `HSHELL_FLASH`: what Windows tells programs that watch the taskbar's windows.
            const FLASH: usize = 0x8006;
            let test = "the_taskbar_takes_each_count_for_a_windows_button_and_flashes_it";
            let Some(_turn) = desktop::turn(test) else {
                return;
            };
            let watcher = TestWindow::new("Pylon test: watcher");
            let window = TestWindow::new("Pylon test: unread");
            let told = unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) };
            assert!(unsafe { RegisterShellHookWindow(watcher.0) }.as_bool());
            let flashed = (told, FLASH, window.0.0 as isize);
            let created = unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) };
            let _ = unsafe { ShowWindow(window.0, SW_SHOWMINNOACTIVE) };
            until("the window has a button", || {
                heard().iter().any(|(message, ..)| *message == created)
            });

            let button = Button::of(window.0).unwrap();
            for count in [1, 9, 10, 0] {
                button.show(count).unwrap();
            }
            drop(button);

            let attention = Attention::start(Some(window.handle().raw()));
            attention.set_unread(7);
            attention.set_flashing(true);
            until("the button flashes", || heard().contains(&flashed));
            attention.set_flashing(false);
            // What was on its way when it ended.
            let settled = std::time::Instant::now() + Duration::from_millis(500);
            until("a moment", || std::time::Instant::now() > settled);
            heard();
            let quiet = std::time::Instant::now() + Duration::from_secs(2);
            until("two seconds", || std::time::Instant::now() > quiet);
            assert!(!heard().contains(&flashed));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::collections::HashMap;

    use futures_lite::StreamExt;
    use zbus::{Connection, MessageStream, OwnedVariant, block_on};

    use super::*;
    use crate::notifications::private_bus::PrivateBus;

    const INTERFACE: &str = "com.canonical.Unity.LauncherEntry";

    /// A dock: it takes every program's updates.
    fn dock(connection: &Connection) -> MessageStream {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(INTERFACE)
            .member("Update")
            .build()
            .unwrap();
        block_on(MessageStream::for_match_rule(rule, connection, None)).unwrap()
    }

    fn read(body: (String, HashMap<String, OwnedVariant>)) -> (String, i64, bool) {
        let (uri, properties) = body;
        (
            uri,
            properties["count"].downcast_ref::<i64>().unwrap(),
            properties["count-visible"].downcast_ref::<bool>().unwrap(),
        )
    }

    fn next(updates: &mut MessageStream) -> (String, i64, bool) {
        let message = block_on(updates.next()).unwrap().unwrap();
        read(message.body().deserialize().unwrap())
    }

    #[test]
    fn the_count_and_whether_it_is_shown_arrive_under_the_installed_programs_name() {
        let bus = PrivateBus::start();
        let connection = bus.connect();
        let mut updates = dock(&connection);
        let uri = "application://app.pylon.client.native.desktop";
        let mut attention = Attention::with(linux::Attention::start_on(bus.bus()));
        attention.set_unread(3);
        assert_eq!(next(&mut updates), (uri.into(), 3, true));
        attention.set_unread(3);
        attention.set_flashing(true);
        attention.set_unread(0);
        // Neither the same count again nor the flashing sent anything.
        assert_eq!(next(&mut updates), (uri.into(), 0, false));
        attention.set_unread(20_000);
        assert_eq!(next(&mut updates), (uri.into(), 9999, true));
        drop(attention);
        assert_eq!(next(&mut updates), (uri.into(), 0, false));
    }

    #[test]
    fn a_dock_that_starts_later_can_ask_for_the_count() {
        let bus = PrivateBus::start();
        let connection = bus.connect();
        let mut updates = dock(&connection);
        let mut attention = Attention::with(linux::Attention::start_on(bus.bus()));
        attention.set_unread(5);
        let message = block_on(updates.next()).unwrap().unwrap();
        let sender = message.header().sender().unwrap().to_owned();
        let answer = block_on(connection.call_method(
            Some(sender),
            linux::PATH,
            Some(INTERFACE),
            "Query",
            &(),
        ))
        .unwrap();
        let (_, count, visible) = read(answer.body().deserialize().unwrap());
        assert_eq!((count, visible), (5, true));
    }
}
