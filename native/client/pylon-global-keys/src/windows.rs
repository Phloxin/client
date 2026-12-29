// Windows Raw Input backend for global keys and mouse side buttons.

use std::{
    collections::VecDeque,
    ffi::c_void,
    mem::size_of,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicIsize, Ordering},
    },
    thread::{self, JoinHandle},
};

use pylon_call_api::{KeyEvent, KeySettings, StoredInputMode};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            RemoteDesktop::{
                NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
                WTSUnRegisterSessionNotification,
            },
        },
        UI::{
            Input::KeyboardAndMouse::GetAsyncKeyState,
            Input::{
                GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
                RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
                RegisterRawInputDevices,
            },
            WindowsAndMessaging::{
                CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                GWLP_USERDATA, GWLP_WNDPROC, GetMessageW, GetWindowLongPtrW, HWND_MESSAGE,
                KillTimer, MSG, PBT_APMSUSPEND, PostMessageW, PostQuitMessage, SetTimer,
                SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
                WM_DESTROY, WM_INPUT, WM_POWERBROADCAST, WM_TIMER, WM_WTSSESSION_CHANGE, WNDPROC,
                WTS_SESSION_LOCK,
            },
        },
    },
    core::PCWSTR,
};

use crate::{
    ParentWindow,
    win_input::{RawKeyboardEvent, RawMouseEvent, WinInputProcessor},
};

const WM_APP_COMMAND: u32 = WM_APP + 1;
const WM_APP_SHUTDOWN: u32 = WM_APP + 2;

const PTT_POLL_TIMER_ID: usize = 1;
const PTT_POLL_INTERVAL_MS: u32 = 50;

const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;
const HID_USAGE_GENERIC_KEYBOARD: u16 = 0x06;

// Null-terminated UTF-16 literals for the built-in STATIC window class and window title.
const STATIC_CLASS_UTF16: &[u16] = &[
    b'S' as u16,
    b'T' as u16,
    b'A' as u16,
    b'T' as u16,
    b'I' as u16,
    b'C' as u16,
    0,
];
const WINDOW_TITLE_UTF16: &[u16] = &[
    b'p' as u16,
    b'y' as u16,
    b'l' as u16,
    b'o' as u16,
    b'n' as u16,
    b'-' as u16,
    b'k' as u16,
    b'e' as u16,
    b'y' as u16,
    b's' as u16,
    0,
];

enum Command {
    Set {
        keys: KeySettings,
        input_mode: StoredInputMode,
    },
    Capture(bool),
}

struct Shared {
    queue: Mutex<VecDeque<Command>>,
    hwnd: AtomicIsize,
    ready: AtomicBool,
    shutting_down: AtomicBool,
}

pub(crate) struct PlatformBackend {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl PlatformBackend {
    pub(crate) fn start(
        _app_id: &'static str,
        _parent: ParentWindow,
        tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
    ) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            hwnd: AtomicIsize::new(0),
            ready: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
        });
        let thread_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("pylon-keys".into())
            .spawn(move || run_thread(thread_shared, tell))
            .ok();

        Self { shared, thread }
    }

    pub(crate) fn set(&self, keys: &KeySettings, input_mode: StoredInputMode) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.push_back(Command::Set {
                keys: keys.clone(),
                input_mode,
            });
        }
        self.wake(WM_APP_COMMAND);
    }

    pub(crate) fn capture(&self, on: bool) -> bool {
        if !self.shared.ready.load(Ordering::Acquire) {
            return false;
        }
        if let Ok(mut q) = self.shared.queue.lock() {
            q.push_back(Command::Capture(on));
        }
        self.wake(WM_APP_COMMAND);
        true
    }

    fn wake(&self, msg: u32) {
        let raw = self.shared.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            // SAFETY: `hwnd` belongs to the live `pylon-keys` thread; `PostMessageW` is
            // thread-safe and returns an error if the window was already destroyed.
            let _ = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)) };
        }
    }
}

impl Drop for PlatformBackend {
    fn drop(&mut self) {
        self.shared.shutting_down.store(true, Ordering::Release);
        self.wake(WM_APP_SHUTDOWN);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct WindowState {
    shared: Arc<Shared>,
    tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
    processor: WinInputProcessor,
    prev_wndproc: WNDPROC,
    ready: bool,
    wts_registered: bool,
    failure_reason: Option<String>,
    timer_running: bool,
    raw_input_buf: Vec<u8>,
}

impl WindowState {
    fn emit(&self, events: Vec<KeyEvent>) {
        for ev in events {
            (self.tell)(ev);
        }
    }

    fn sync_ptt_timer(&mut self, hwnd: HWND) {
        let need_timer = self.processor.is_ptt_held();
        if need_timer && !self.timer_running {
            // SAFETY: `hwnd` is owned by this thread.
            let id = unsafe { SetTimer(Some(hwnd), PTT_POLL_TIMER_ID, PTT_POLL_INTERVAL_MS, None) };
            self.timer_running = id != 0;
        } else if !need_timer && self.timer_running {
            // SAFETY: `hwnd` is owned by this thread.
            let _ = unsafe { KillTimer(Some(hwnd), PTT_POLL_TIMER_ID) };
            self.timer_running = false;
        }
    }

    fn drain_commands(&mut self, hwnd: HWND) {
        let commands: Vec<Command> = {
            let Ok(mut q) = self.shared.queue.lock() else {
                return;
            };
            q.drain(..).collect()
        };
        for cmd in commands {
            match cmd {
                Command::Set { keys, input_mode } => {
                    let events = self.processor.set(
                        &keys,
                        input_mode,
                        self.ready,
                        self.failure_reason.as_deref(),
                    );
                    self.emit(events);
                }
                Command::Capture(on) => {
                    self.processor.set_capture(on);
                }
            }
        }
        self.sync_ptt_timer(hwnd);
    }

    fn handle_raw_input(&mut self, hwnd: HWND, lparam: LPARAM) {
        let hraw = HRAWINPUT(lparam.0 as *mut c_void);
        let mut size: u32 = 0;
        let header_size = size_of::<RAWINPUTHEADER>() as u32;

        // SAFETY: querying the required byte length for `hraw`.
        let query = unsafe { GetRawInputData(hraw, RID_INPUT, None, &mut size, header_size) };
        if query == u32::MAX || size < header_size {
            return;
        }

        if self.raw_input_buf.len() < size as usize {
            self.raw_input_buf.resize(size as usize, 0);
        }
        let mut written = size;
        // SAFETY: `raw_input_buf` has at least `size` bytes.
        let read = unsafe {
            GetRawInputData(
                hraw,
                RID_INPUT,
                Some(self.raw_input_buf.as_mut_ptr() as *mut c_void),
                &mut written,
                header_size,
            )
        };
        if read == u32::MAX || (read as usize) < size_of::<RAWINPUTHEADER>() {
            return;
        }

        // SAFETY: `GetRawInputData` wrote a valid `RAWINPUT` structure (unaligned read avoids
        // alignment assumptions on `Vec<u8>`).
        let raw =
            unsafe { std::ptr::read_unaligned(self.raw_input_buf.as_ptr() as *const RAWINPUT) };
        let events = if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
            // SAFETY: `dwType == RIM_TYPEKEYBOARD` selects the `keyboard` union field.
            let kb = unsafe { raw.data.keyboard };
            self.processor.on_raw_keyboard(RawKeyboardEvent {
                make_code: kb.MakeCode,
                flags: kb.Flags,
                vkey: kb.VKey,
            })
        } else if raw.header.dwType == RIM_TYPEMOUSE.0 {
            // SAFETY: `dwType == RIM_TYPEMOUSE` selects the `mouse` union field.
            let mouse = unsafe { raw.data.mouse };
            // SAFETY: reading `usButtonFlags` from the `RAWMOUSE` button union.
            let button_flags = unsafe { mouse.Anonymous.Anonymous.usButtonFlags };
            self.processor.on_raw_mouse(RawMouseEvent { button_flags })
        } else {
            Vec::new()
        };

        self.emit(events);
        self.sync_ptt_timer(hwnd);
    }

    fn handle_ptt_poll(&mut self, hwnd: HWND) {
        let events = self.processor.poll_held_ptt(is_async_vkey_down);
        self.emit(events);
        self.sync_ptt_timer(hwnd);
    }

    fn handle_lock_or_suspend(&mut self, hwnd: HWND) {
        let events = self.processor.on_session_lock_or_suspend();
        self.emit(events);
        self.sync_ptt_timer(hwnd);
    }
}

fn is_async_vkey_down(vkey: u16) -> bool {
    // SAFETY: `GetAsyncKeyState` is safe to call with any virtual-key code.
    let state = unsafe { GetAsyncKeyState(vkey as i32) };
    (state as u16 & 0x8000) != 0
}

fn run_thread(shared: Arc<Shared>, tell: Arc<dyn Fn(KeyEvent) + Send + Sync>) {
    let hinstance: Option<HINSTANCE> = unsafe { GetModuleHandleW(None) }.ok().map(HINSTANCE::from);

    // SAFETY: creates a message-only window owned by this thread using the built-in STATIC class.
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(STATIC_CLASS_UTF16.as_ptr()),
            PCWSTR::from_raw(WINDOW_TITLE_UTF16.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            hinstance,
            None,
        )
    } {
        Ok(hwnd) => hwnd,
        Err(err) => {
            tracing::warn!("pylon-keys failed to create message-only window: {err}");
            report_startup_failure(&shared, &tell, &format!("Window creation failed: {err}"));
            return;
        }
    };

    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_KEYBOARD,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
        RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_MOUSE,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
    ];

    let (ready, failure_reason) =
        match unsafe { RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32) } {
            Ok(()) => (true, None),
            Err(err) => {
                tracing::warn!("pylon-keys failed to register raw input devices: {err}");
                (false, Some(format!("Raw input registration failed: {err}")))
            }
        };

    // Session lock notifications (best-effort; 50 ms polling still acts as a fallback).
    let wts_registered =
        unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }.is_ok();

    let mut processor = WinInputProcessor::new();
    if ready {
        processor.seed_held_vkeys(is_async_vkey_down);
    }

    let mut state = Box::new(WindowState {
        shared: Arc::clone(&shared),
        tell,
        processor,
        prev_wndproc: None,
        ready,
        wts_registered,
        failure_reason,
        timer_running: false,
        raw_input_buf: Vec::with_capacity(64),
    });

    let state_ptr = &mut *state as *mut WindowState;
    // SAFETY: `state` stays pinned on this stack frame until after the message loop exits and the
    // window is destroyed.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wnd_proc as *const () as isize);
        if prev != 0 {
            state.prev_wndproc = Some(std::mem::transmute::<
                isize,
                unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
            >(prev));
        }
    }

    shared.ready.store(ready, Ordering::Release);
    shared.hwnd.store(hwnd.0 as isize, Ordering::Release);

    if shared.shutting_down.load(Ordering::Acquire) {
        let _ = unsafe { DestroyWindow(hwnd) };
    } else {
        state.drain_commands(hwnd);
        let mut msg = MSG::default();
        // SAFETY: standard Win32 message loop; `GetMessageW` returns > 0 for messages, 0 on
        // `WM_QUIT`, and -1 on error.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    shared.hwnd.store(0, Ordering::Release);
    shared.ready.store(false, Ordering::Release);

    if ready {
        let remove = [
            RAWINPUTDEVICE {
                usUsagePage: HID_USAGE_PAGE_GENERIC,
                usUsage: HID_USAGE_GENERIC_KEYBOARD,
                dwFlags: RIDEV_REMOVE,
                hwndTarget: HWND::default(),
            },
            RAWINPUTDEVICE {
                usUsagePage: HID_USAGE_PAGE_GENERIC,
                usUsage: HID_USAGE_GENERIC_MOUSE,
                dwFlags: RIDEV_REMOVE,
                hwndTarget: HWND::default(),
            },
        ];
        let _ = unsafe { RegisterRawInputDevices(&remove, size_of::<RAWINPUTDEVICE>() as u32) };
    }
}

fn report_startup_failure(
    shared: &Shared,
    tell: &Arc<dyn Fn(KeyEvent) + Send + Sync>,
    reason: &str,
) {
    let mut processor = WinInputProcessor::new();
    let commands: Vec<Command> = shared
        .queue
        .lock()
        .map(|mut q| q.drain(..).collect())
        .unwrap_or_default();
    for cmd in commands {
        if let Command::Set { keys, input_mode } = cmd {
            for ev in processor.set(&keys, input_mode, false, Some(reason)) {
                tell(ev);
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` points to `WindowState` for the entire lifetime of the subclass.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    match msg {
        WM_INPUT => {
            state.handle_raw_input(hwnd, lparam);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PTT_POLL_TIMER_ID => {
            state.handle_ptt_poll(hwnd);
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE if wparam.0 as u32 == WTS_SESSION_LOCK => {
            state.handle_lock_or_suspend(hwnd);
            LRESULT(0)
        }
        WM_POWERBROADCAST if wparam.0 as u32 == PBT_APMSUSPEND => {
            state.handle_lock_or_suspend(hwnd);
            LRESULT(0)
        }
        WM_APP_COMMAND => {
            state.drain_commands(hwnd);
            LRESULT(0)
        }
        WM_APP_SHUTDOWN => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            if state.timer_running {
                let _ = unsafe { KillTimer(Some(hwnd), PTT_POLL_TIMER_ID) };
                state.timer_running = false;
            }
            if state.wts_registered {
                let _ = unsafe { WTSUnRegisterSessionNotification(hwnd) };
                state.wts_registered = false;
            }
            let prev = state.prev_wndproc;
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            if let Some(prev) = prev {
                unsafe { CallWindowProcW(Some(prev), hwnd, msg, wparam, lparam) }
            } else {
                LRESULT(0)
            }
        }
        _ => {
            if let Some(prev) = state.prev_wndproc {
                unsafe { CallWindowProcW(Some(prev), hwnd, msg, wparam, lparam) }
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }
}
