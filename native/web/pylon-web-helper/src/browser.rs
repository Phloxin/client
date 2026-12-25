//! The engine as a whole: the switches it runs with, and what the client says.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use cef::*;
use pylon_web_ipc::{Packet, Receiver, SHELL_ORIGIN, ToHelper, ToHost};

use crate::{
    link, page, surface,
    surface::{Pages, Surface},
    text,
};

/// The engine's own features that are off.
const OFF: &str = concat!(
    // The keyboard's play and pause keys stay the desktop's.
    "HardwareMediaKeyHandling,MediaSessionService,",
    // The scale of a page is what the client says, not what the compositor would have for a window.
    "WaylandFractionalScaleV1,",
    // Asks Google at every start what its search may offer here.
    "AimEnabled,AimServerEligibilityEnabled,AimServerRequestOnStartupEnabled,",
    // Asks Google for the time, and connects to its search before anyone searches.
    "NetworkTimeServiceQuerying,PreconnectToSearch",
);
/// What the engine is to find as its user's settings, before it has begun: it fetches the word lists
/// of its spelling check as it starts. And no connection is made on a guess (2 is "never"): a guess
/// at the address of our own pages asks the network for it. A page that prints would wait for a
/// dialog of the system's, on Windows, and nothing of it would run until that is closed.
const PREFERENCES: &str = r#"{
    "browser": { "enable_spellchecking": false },
    "spellcheck": { "dictionaries": [] },
    "net": { "network_prediction_options": 2 },
    "printing": { "enabled": false }
}"#;

/// Puts the settings into the engine's folder.
pub fn write_preferences(folder: &std::path::Path) -> std::io::Result<()> {
    let folder = folder.join("Default");
    std::fs::create_dir_all(&folder)?;
    std::fs::write(folder.join("Preferences"), PREFERENCES)
}

wrap_app! {
    pub struct HelperApp {}

    impl App {
        fn on_before_command_line_processing(
            &self,
            process_type: Option<&CefString>,
            line: Option<&mut CommandLine>,
        ) {
            // The engine passes on what its processes need.
            let first = process_type.is_none_or(|kind| kind.to_string().is_empty());
            let Some(line) = line.filter(|_| first) else {
                return;
            };
            for switch in [
                // Sound goes to the client only. The handler alone lets the first moments out.
                "disable-audio-output",
                // Nothing the engine does for itself: no downloads of parts, no reports.
                "disable-component-update",
                "disable-background-networking",
                "disable-breakpad",
            ] {
                line.append_switch(Some(&text(switch)));
            }
            for (switch, value) in [
                // The click that starts a video is in the client's window, never in the page.
                ("autoplay-policy", "no-user-gesture-required"),
                ("disable-features", OFF),
                // Nothing is kept, so there is nothing to lock, and no question from a key ring.
                ("password-store", "basic"),
                #[cfg(target_os = "linux")]
                // The one that draws and decodes with the graphics card with no window.
                ("ozone-platform", "wayland"),
            ] {
                line.append_switch_with_value(Some(&text(switch)), Some(&text(value)));
            }
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(Helper::new())
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(page::PageSide::new())
        }
    }
}

/// The client's messages, until the engine is ready for them.
static FROM_HOST: Mutex<Option<Receiver>> = Mutex::new(None);
/// Where the pages keep what they keep.
static PAGES_CONTEXT: Mutex<Option<RequestContext>> = Mutex::new(None);

/// Another reference to where the pages keep what they keep. None when there is none, and then no
/// page may be made: it would be given one on the disk.
pub fn pages_context() -> Option<RequestContext> {
    PAGES_CONTEXT.lock().unwrap().clone()
}

/// Nothing is opened any more, and the helper ends with its last page.
static ENDING: AtomicBool = AtomicBool::new(false);

pub fn begin(from_host: Receiver) {
    *FROM_HOST.lock().unwrap() = Some(from_host);
}

wrap_browser_process_handler! {
    struct Helper {}

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            // With no path for its storage it keeps everything in memory. The engine's own first one
            // is said to do so too and does not.
            let settings = RequestContextSettings::default();
            let context = request_context_create_context(Some(&settings), None);
            let (scheme, host) = SHELL_ORIGIN.split_once("://").expect("an address");
            if let Some(context) = &context {
                context.register_scheme_handler_factory(
                    Some(&text(scheme)),
                    Some(&text(host)),
                    Some(&mut Pages::new()),
                );
            }
            *PAGES_CONTEXT.lock().unwrap() = context;
            let Some(from_host) = FROM_HOST.lock().unwrap().take() else {
                return;
            };
            std::thread::spawn(move || listen(from_host));
            link::say(ToHost::Ready);
        }
    }
}

/// The engine wants every reference back before it is shut down.
pub fn forget_context() {
    *PAGES_CONTEXT.lock().unwrap() = None;
}

/// Taken out when it is run: the engine shares what it is given.
type Once = std::sync::Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

wrap_task! {
    struct Work {
        run: Once,
    }

    impl Task {
        fn execute(&self) {
            let run = self.run.lock().unwrap().take();
            if let Some(run) = run {
                run();
            }
        }
    }
}

/// Runs `work` on the engine's main thread, in the order it was asked for.
pub fn on_main(work: impl FnOnce() + Send + 'static) {
    let run: Box<dyn FnOnce() + Send> = Box::new(work);
    let run = std::sync::Arc::new(Mutex::new(Some(run)));
    post_task(ThreadId::UI, Some(&mut Work::new(run)));
}

fn listen(mut from_host: Receiver) {
    // An end without a word, or with half of one, is the client's end.
    while let Ok(Some(packet)) = from_host.receive::<ToHelper>() {
        let last = matches!(packet.message, ToHelper::Shutdown);
        on_main(move || obey(packet));
        if last {
            break;
        }
    }
    on_main(end);
    // The engine has a moment to close what is open. Nothing is lost if it does not.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    exit_now();
}

fn exit_now() -> ! {
    #[cfg(target_os = "linux")]
    // SAFETY: terminates the process immediately without running destructors or crash handlers.
    unsafe {
        libc::_exit(0);
    }
    #[cfg(windows)]
    // SAFETY: terminates the process immediately without triggering crash dumps.
    unsafe {
        windows_sys::Win32::System::Threading::ExitProcess(0);
    }
}

fn end() {
    ENDING.store(true, Ordering::Relaxed);
    surface::close_all();
    end_if_empty();
}

/// Ends the helper when it is to end and its last page is gone.
pub fn end_if_empty() {
    if ENDING.load(Ordering::Relaxed) && surface::none_open() {
        quit_message_loop();
    }
}

/// Does what the client asked. On the engine's main thread.
fn obey(packet: Packet<ToHelper>) {
    let Packet {
        message,
        bytes,
        memory,
    } = packet;
    let on = |surface, act: &dyn Fn(&Surface)| {
        // One that has gone meanwhile is no mistake.
        if let Some(surface) = surface::find(surface) {
            act(&surface);
        }
    };
    match message {
        ToHelper::Open {
            surface,
            view,
            generation,
            frame_rate,
            checksums,
        } => {
            if let Some(pictures) = memory.filter(|_| !ENDING.load(Ordering::Relaxed)) {
                let open = surface::Open {
                    id: surface,
                    document: bytes,
                    pictures,
                    view,
                    generation,
                    frame_rate,
                    checksums,
                };
                surface::open(open);
            }
        }
        ToHelper::Sound { surface } => {
            if let (Some(surface), Some(memory)) = (surface::find(surface), memory) {
                surface.set_sound(memory);
            }
        }
        ToHelper::View {
            surface,
            view,
            generation,
        } => {
            if let Some(surface) = surface::find(surface) {
                surface.set_view(view, generation, memory);
            }
        }
        ToHelper::Hidden { surface, hidden } => on(surface, &|s| s.set_hidden(hidden)),
        ToHelper::Focus { surface, focused } => on(surface, &|s| s.set_focus(focused)),
        ToHelper::Pointer { surface, pointer } => on(surface, &|s| s.pointer(&pointer)),
        ToHelper::Wheel { surface, wheel } => on(surface, &|s| s.wheel(&wheel)),
        ToHelper::Key { surface, key } => on(surface, &|s| s.key(&key)),
        ToHelper::Text { surface, text } => on(surface, &|s| s.text(&text)),
        ToHelper::Compose {
            surface,
            composition,
        } => on(surface, &|s| s.compose(&composition)),
        ToHelper::Edit { surface, edit } => on(surface, &|s| s.edit(edit)),
        ToHelper::Post { surface } => on(surface, &|s| s.post(&bytes)),
        ToHelper::Close { surface } => on(surface, &|s| s.close()),
        ToHelper::Shutdown => {}
    }
}
