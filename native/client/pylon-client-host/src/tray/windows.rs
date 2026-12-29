// The icon in the taskbar's notification area. Explorer draws it and sends what the user does with
// it to a window of ours, which is never shown and lives on a thread of its own: Explorer can
// take seconds to answer, and an open menu holds its thread until it is closed.

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NIM_SETVERSION, NIN_SELECT, NINF_KEY, NOTIFY_ICON_MESSAGE, NOTIFYICON_VERSION_4,
                NOTIFYICONDATAW, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow,
                DispatchMessageW, EndMenu, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, HMENU,
                MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
                RegisterWindowMessageW, SetForegroundWindow, SetWindowLongPtrW, TPM_NONOTIFY,
                TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
                WM_DESTROY, WM_NULL, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{Error, HSTRING, Owned, PCWSTR, Result, w},
};

use super::{MENU, MenuEntry, TrayEvent, TrayState};
use crate::attention::windows::{Icon, let_explorer_send};

const CLASS: PCWSTR = w!("PylonTray");
/// The one icon of its window.
const ICON_ID: u32 = 1;
/// From Explorer: something was done with the icon.
const FROM_ICON: u32 = WM_APP + 1;
/// From `Tray`: there is a new state, or it is over.
const NEW_STATE: u32 = WM_APP + 2;
const STOP: u32 = WM_APP + 3;
/// The icon was chosen with the keyboard.
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
/// How long dropping it waits for the icon to be gone.
const GONE_WITHIN: Duration = Duration::from_millis(500);

type Tell = Arc<dyn Fn(TrayEvent) + Send + Sync>;

pub(super) struct Tray {
    state: Arc<Mutex<TrayState>>,
    /// The `HWND` of the icon's window. None when there could be none.
    window: Option<isize>,
    /// Its other end closes with the thread.
    ended: mpsc::Receiver<()>,
}

impl Tray {
    pub(super) fn start(tell: Tell) -> Self {
        let state = Arc::new(Mutex::new(TrayState::default()));
        let (opened, window) = mpsc::channel();
        let (alive, ended) = mpsc::channel();
        let shared = Arc::clone(&state);
        let started = thread::Builder::new()
            .name("pylon-tray".into())
            .spawn(move || {
                let _alive = alive;
                if let Err(err) = run(shared, tell, &opened) {
                    tracing::warn!(%err, "no tray item");
                }
            });
        if let Err(err) = started {
            tracing::warn!(%err, "no thread for the tray item");
        }
        Self {
            state,
            // The window is there before Explorer is asked for anything.
            window: window.recv().ok(),
            ended,
        }
    }

    pub(super) fn set(&self, state: TrayState) {
        let old = std::mem::replace(&mut *self.state.lock().unwrap(), state);
        if old != state {
            self.post(NEW_STATE);
        }
    }

    fn post(&self, message: u32) {
        let Some(window) = self.window else { return };
        let window = HWND(window as *mut c_void);
        // SAFETY: a message without pointers. If the window is gone, the call fails.
        if let Err(err) = unsafe { PostMessageW(Some(window), message, WPARAM(0), LPARAM(0)) } {
            tracing::debug!(%err, "the tray item was not told");
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.post(STOP);
        let _ = self.ended.recv_timeout(GONE_WITHIN);
    }
}

fn run(state: Arc<Mutex<TrayState>>, tell: Tell, opened: &mpsc::Sender<isize>) -> Result<()> {
    let item = Item::open(state, tell)?;
    let _ = opened.send(item.window.0 as isize);
    item.show();
    let mut message = MSG::default();
    // SAFETY: `message` outlives the calls, and the window procedure is the one below.
    while item.is_open() && unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        unsafe { DispatchMessageW(&message) };
    }
    Ok(())
}

/// Not a message-only window: Explorer's word that there is a new taskbar goes to all top-level
/// windows, and those are none.
fn open_window() -> Result<HWND> {
    // SAFETY: the class is fully given, its name and procedure are there for as long as the program.
    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_procedure),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            let err = Error::from_thread();
            if err.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(err);
            }
        }
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("Pylon"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }
}

/// Each entry's id is its place in `MENU`, counted from 1.
fn menu() -> Result<Owned<HMENU>> {
    // SAFETY: the menu is ours alone, and each text outlives the call that copies it.
    unsafe {
        let menu = Owned::new(CreatePopupMenu()?);
        for (n, entry) in MENU.iter().enumerate() {
            match entry {
                MenuEntry::Item(text, _) => {
                    AppendMenuW(*menu, MF_STRING, n + 1, &HSTRING::from(*text))?;
                }
                MenuEntry::Separator => AppendMenuW(*menu, MF_SEPARATOR, 0, None)?,
            }
        }
        Ok(menu)
    }
}

/// What the window's thread has. The window procedure can be called again from inside most of the
/// calls below, so nothing here stays borrowed across one.
struct Item {
    window: HWND,
    state: Arc<Mutex<TrayState>>,
    tell: Tell,
    menu: Owned<HMENU>,
    taskbar_created: u32,
    /// The one Explorer was given last.
    icon: RefCell<Option<Icon>>,
    /// Whether this icon's messages come in the form that `icon_event` reads.
    versioned: Cell<bool>,
    refused: Cell<bool>,
}

impl Item {
    /// Boxed, since its window has its address.
    fn open(state: Arc<Mutex<TrayState>>, tell: Tell) -> Result<Box<Self>> {
        // SAFETY: the name is a constant that ends in 0.
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        if taskbar_created == 0 {
            return Err(Error::from_thread());
        }
        let menu = menu()?;
        let window = open_window()?;
        let item = Box::new(Self {
            window,
            state,
            tell,
            menu,
            taskbar_created,
            icon: RefCell::new(None),
            versioned: Cell::new(false),
            refused: Cell::new(false),
        });
        // SAFETY: the window is ours, and it is destroyed at the latest when `item` is dropped.
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, &raw const *item as isize) };
        let_explorer_send(window, taskbar_created);
        Ok(item)
    }

    fn is_open(&self) -> bool {
        // SAFETY: reads a number, which is 0 for a window that is gone.
        unsafe { GetWindowLongPtrW(self.window, GWLP_USERDATA) != 0 }
    }

    fn show(&self) {
        let state = *self.state.lock().unwrap();
        let icon = match Icon::new(state.icon_rgba()) {
            Ok(icon) => icon,
            Err(err) => {
                tracing::warn!(%err, "no icon for the tray");
                return;
            }
        };
        let data = self.data_for(state, &icon);
        // Explorer has the icon unless this is the first time or Explorer is a new one. It may also
        // have taken one that it was too slow to answer for.
        if !notify(NIM_MODIFY, &data) {
            self.versioned.set(false);
            if !notify(NIM_ADD, &data) {
                // Without a taskbar for now, or for good. The next state tries again, and so does
                // the message that there is a taskbar.
                if !self.refused.replace(true) {
                    tracing::info!("the taskbar did not take the tray item");
                }
                return;
            }
        }
        self.refused.set(false);
        if !self.versioned.get() {
            let mut data = self.data();
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            self.versioned.set(notify(NIM_SETVERSION, &data));
        }
        self.icon.replace(Some(icon));
    }

    fn remove(&self) {
        notify(NIM_DELETE, &self.data());
        self.icon.take();
    }

    fn data_for(&self, state: TrayState, icon: &Icon) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: FROM_ICON,
            hIcon: icon.handle(),
            ..self.data()
        };
        // The last place stays 0.
        let places = data.szTip.len() - 1;
        let tooltip = state.tooltip();
        for (to, from) in data.szTip[..places].iter_mut().zip(tooltip.encode_utf16()) {
            *to = from;
        }
        data
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: ICON_ID,
            ..Default::default()
        }
    }

    /// `at` is where on the screen, `what` the event with the icon's id above it.
    fn icon_event(&self, at: WPARAM, what: LPARAM) {
        match what.0 as u32 & 0xffff {
            // Of a double click each of its clicks is told, so that needs nothing of its own.
            NIN_SELECT | NIN_KEYSELECT => (self.tell)(TrayEvent::Open {
                activation_token: None,
            }),
            WM_CONTEXTMENU => self.open_menu(POINT {
                x: i32::from(at.0 as u16 as i16),
                y: i32::from((at.0 >> 16) as u16 as i16),
            }),
            _ => {}
        }
    }

    fn open_menu(&self, at: POINT) {
        // SAFETY: the window and the menu are this thread's and alive.
        let chosen = unsafe {
            // A menu whose window is not in front stays open when the user clicks elsewhere.
            let _ = SetForegroundWindow(self.window);
            let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
            let chosen = TrackPopupMenuEx(*self.menu, flags.0, at.x, at.y, self.window, None);
            // Without a message after it, the next menu may close as soon as it opens.
            let _ = PostMessageW(Some(self.window), WM_NULL, WPARAM(0), LPARAM(0));
            chosen.0
        };
        // 0 when it was closed without a choice.
        let entry = usize::try_from(chosen)
            .ok()
            .and_then(|id| id.checked_sub(1));
        if let Some(entry) = entry
            && let Some(MenuEntry::Item(_, event)) = MENU.into_iter().nth(entry)
        {
            (self.tell)(event);
        }
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        // Still there only when the loop ended on an error.
        if self.is_open() {
            // SAFETY: the window is this thread's.
            let _ = unsafe { DestroyWindow(self.window) };
        }
    }
}

fn notify(message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
    // SAFETY: `data` says its own size, and its handles are alive.
    unsafe { Shell_NotifyIconW(message, data) }.as_bool()
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: 0, or the window's `Item`, which is there until the window is not.
    let item = unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const Item).as_ref() };
    let Some(item) = item else {
        // SAFETY: what the system passed in, passed on.
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    };
    match message {
        FROM_ICON => item.icon_event(wparam, lparam),
        NEW_STATE => item.show(),
        STOP => {
            // An open menu runs a loop of its own, further down this stack.
            // SAFETY: the window is this thread's.
            unsafe {
                let _ = EndMenu();
                if let Err(err) = DestroyWindow(window) {
                    tracing::warn!(%err, "the tray item's window stays");
                }
            }
        }
        // Not anybody else's to close.
        WM_CLOSE => {}
        WM_DESTROY => {
            item.remove();
            // SAFETY: no message from here on finds `item`.
            unsafe {
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
        }
        _ if message == item.taskbar_created => item.show(),
        // SAFETY: as above.
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use windows::Win32::{
        Foundation::RECT,
        UI::{
            Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN},
            Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect},
            WindowsAndMessaging::{
                GUI_INMENUMODE, GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId,
                IsWindow, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEMOVE,
            },
        },
    };

    use super::*;
    use crate::{
        attention::windows::desktop::{self, expect, until},
        tray::VoiceState,
    };

    const OPEN: TrayEvent = TrayEvent::Open {
        activation_token: None,
    };

    fn start() -> (Tray, mpsc::Receiver<TrayEvent>) {
        let (tell, events) = teller();
        (Tray::start(tell), events)
    }

    fn teller() -> (Tell, mpsc::Receiver<TrayEvent>) {
        let (tx, events) = mpsc::channel();
        let tx = Mutex::new(tx);
        let tell = Arc::new(move |event| {
            let _ = tx.lock().unwrap().send(event);
        });
        (tell, events)
    }

    fn window(tray: &Tray) -> HWND {
        HWND(tray.window.unwrap() as *mut c_void)
    }

    fn post(window: HWND, message: u32, wparam: usize, lparam: isize) {
        unsafe { PostMessageW(Some(window), message, WPARAM(wparam), LPARAM(lparam)) }.unwrap();
    }

    /// What Explorer sends for `event` at 200, 100 on the screen.
    fn from_explorer(window: HWND, event: u32) {
        let what = event | ICON_ID << 16;
        post(window, FROM_ICON, 200 | 100 << 16, what as isize);
    }

    fn menu_is_open(window: HWND) -> bool {
        let thread = unsafe { GetWindowThreadProcessId(window, None) };
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetGUIThreadInfo(thread, &mut info) }.unwrap();
        info.flags.contains(GUI_INMENUMODE)
    }

    /// Where Explorer has the icon of `window`. An error when it has none.
    fn place(window: HWND) -> Result<RECT> {
        let icon = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: window,
            uID: ICON_ID,
            ..Default::default()
        };
        unsafe { Shell_NotifyIconGetRect(&icon) }
    }

    fn all_states() -> impl Iterator<Item = TrayState> {
        [
            VoiceState::Idle,
            VoiceState::Talking,
            VoiceState::Muted,
            VoiceState::Deafened,
        ]
        .into_iter()
        .flat_map(|voice| [0, 3].map(|unread| TrayState { voice, unread }))
    }

    #[test]
    fn a_choice_of_the_icon_opens_the_window_and_other_messages_do_not() {
        let (tray, events) = start();
        // What a double click sends, after the pointer came over the icon.
        for event in [
            WM_MOUSEMOVE,
            WM_LBUTTONUP,
            NIN_SELECT,
            WM_LBUTTONDBLCLK,
            NIN_KEYSELECT,
        ] {
            from_explorer(window(&tray), event);
        }
        assert_eq!(expect(&events), OPEN);
        assert_eq!(expect(&events), OPEN);
        drop(tray);
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn nobody_elses_close_ends_the_item_and_dropping_it_does() {
        let (tray, events) = start();
        let window = window(&tray);
        post(window, WM_CLOSE, 0, 0);
        from_explorer(window, NIN_SELECT);
        assert_eq!(expect(&events), OPEN);
        drop(tray);
        assert!(!unsafe { IsWindow(Some(window)) }.as_bool());
        // The thread and with it `tell` are gone.
        assert_eq!(events.recv(), Err(mpsc::RecvError));
    }

    #[test]
    fn each_state_gives_explorer_its_tooltip_and_its_icon() {
        let (tell, _events) = teller();
        let item = Item::open(Arc::default(), tell).unwrap();
        for state in all_states() {
            let icon = Icon::new(state.icon_rgba()).unwrap();
            let data = item.data_for(state, &icon);
            let tip = data.szTip;
            let end = tip.iter().position(|unit| *unit == 0).unwrap();
            assert_eq!(String::from_utf16(&tip[..end]).unwrap(), state.tooltip());
            assert_eq!(data.hIcon, icon.handle());
            assert!(data.uFlags.contains(NIF_ICON | NIF_TIP | NIF_MESSAGE));
        }
    }

    #[test]
    fn the_menus_entries_come_back_as_their_events() {
        let test = "the_menus_entries_come_back_as_their_events";
        let Some(_turn) = desktop::turn(test) else {
            return;
        };
        let (tray, events) = start();
        let window = window(&tray);
        let entries = MENU.into_iter().filter_map(|entry| match entry {
            MenuEntry::Item(_, event) => Some(event),
            MenuEntry::Separator => None,
        });
        for (n, event) in entries.enumerate() {
            from_explorer(window, WM_CONTEXTMENU);
            until("the menu is open", || menu_is_open(window));
            for _ in 0..=n {
                post(window, WM_KEYDOWN, VK_DOWN.0.into(), 0);
            }
            post(window, WM_KEYDOWN, VK_RETURN.0.into(), 0);
            assert_eq!(expect(&events), event);
            until("the menu is closed", || !menu_is_open(window));
        }
        // Left without a choice.
        from_explorer(window, WM_CONTEXTMENU);
        until("the menu is open", || menu_is_open(window));
        post(window, WM_KEYDOWN, VK_ESCAPE.0.into(), 0);
        until("the menu is closed", || !menu_is_open(window));
        // Dropped with the menu open.
        from_explorer(window, WM_CONTEXTMENU);
        until("the menu is open", || menu_is_open(window));
        let begun = Instant::now();
        drop(tray);
        assert!(begun.elapsed() < GONE_WITHIN);
        assert!(!unsafe { IsWindow(Some(window)) }.as_bool());
        assert_eq!(events.recv(), Err(mpsc::RecvError));
    }

    #[test]
    fn explorer_has_the_icon_through_every_state_and_a_new_taskbar_until_it_is_dropped() {
        let test =
            "explorer_has_the_icon_through_every_state_and_a_new_taskbar_until_it_is_dropped";
        let Some(_turn) = desktop::turn(test) else {
            return;
        };
        let (tell, _events) = teller();
        let state = Arc::new(Mutex::new(TrayState::default()));
        let item = Item::open(Arc::clone(&state), tell).unwrap();
        assert!(place(item.window).is_err());
        for new in all_states() {
            *state.lock().unwrap() = new;
            item.show();
            assert!(!item.refused.get() && item.versioned.get(), "{new:?}");
            let icon = Icon::new(new.icon_rgba()).unwrap();
            assert!(notify(NIM_MODIFY, &item.data_for(new, &icon)), "{new:?}");
            assert!(item.icon.borrow().is_some());
        }
        place(item.window).unwrap();

        // As when Explorer has started anew: it does not have the icon, and says that it is there.
        assert!(notify(NIM_DELETE, &item.data()));
        assert!(place(item.window).is_err());
        let created = item.taskbar_created;
        unsafe { window_procedure(item.window, created, WPARAM(0), LPARAM(0)) };
        place(item.window).unwrap();
        assert!(item.versioned.get());
        drop(item);

        let (tray, _events) = start();
        let window = window(&tray);
        until("the icon is there", || place(window).is_ok());
        drop(tray);
        assert!(place(window).is_err());
    }
}
