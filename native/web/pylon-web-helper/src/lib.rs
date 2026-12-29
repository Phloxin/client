//! Draws web pages off screen for the client: the activities' bundles and a chat's YouTube videos.
//!
//! One process of the client's, which the client starts (`pylon-web-host`), tells what to do over
//! the control channel, and ends. It opens no window and no sound device, writes nothing that
//! outlives it, and goes when the client goes. The browser engine starts its own processes from the
//! same program; those that run pages are confined, and nothing of a page is passed on before that
//! has been seen to be so (`confined`).

mod browser;
mod confined;
mod input;
mod link;
mod page;
mod preflight;
mod surface;

use cef::*;
use pylon_web_ipc::{ChildEnd, PROTOCOL, Refusal, ToHost};

/// What the client starts this with. Anything else on the command line keeps it from starting: the
/// engine has switches that take its protections away.
const CHANNEL: &str = "--pylon-channel=";
const PROFILE: &str = "--pylon-profile=";
const LANGUAGE: &str = "--pylon-language=";

struct Start {
    channel: String,
    profile: String,
    language: String,
}

impl Start {
    fn read(arguments: impl Iterator<Item = String>) -> Option<Self> {
        let (mut channel, mut profile, mut language) = (None, None, None);
        for argument in arguments {
            let place = [
                (CHANNEL, &mut channel),
                (PROFILE, &mut profile),
                (LANGUAGE, &mut language),
            ]
            .into_iter()
            .find_map(|(name, place)| Some((argument.strip_prefix(name)?.to_owned(), place)));
            let (value, place) = place?;
            if place.replace(value).is_some() {
                return None;
            }
        }
        Some(Self {
            channel: channel?,
            profile: profile?,
            language: language?,
        })
    }
}

fn text(value: &str) -> CefString {
    CefString::from(value)
}

/// Runs one of the engine's processes, or the helper itself. The exit code.
pub fn run(main_args: &MainArgs, sandbox_info: *mut u8) -> i32 {
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let mut app = browser::HelperApp::new();
    let code = execute_process(Some(main_args), Some(&mut app), sandbox_info);
    if code >= 0 {
        return code;
    }

    let Some(start) = Start::read(std::env::args().skip(1)) else {
        eprintln!("This program is started by Pylon.");
        return 2;
    };
    // SAFETY: the client started this process with the handles it names here, for this, and nothing
    // has used them since.
    let Ok(channel) = (unsafe { ChildEnd::inherited(&start.channel) }) else {
        return 2;
    };
    let (mut to_host, from_host) = channel.connect();
    let hello = ToHost::Hello {
        protocol: PROTOCOL,
        engine: format!(
            "{}.{}.{}.{}",
            sys::CHROME_VERSION_MAJOR,
            sys::CHROME_VERSION_MINOR,
            sys::CHROME_VERSION_BUILD,
            sys::CHROME_VERSION_PATCH
        ),
    };
    if to_host.send(&hello, &[], None).is_err() {
        return 2;
    }
    // Before anything has made a thread, as this may fork.
    if let Err(why) = preflight::check(sandbox_info) {
        let _ = to_host.send(&ToHost::CannotStart { why }, &[], None);
        return 3;
    }

    // Without them the engine works the same, and only fetches what nobody needs.
    let _ = browser::write_preferences(start.profile.as_ref());
    browser::begin(from_host);
    let settings = Settings {
        no_sandbox: 0,
        windowless_rendering_enabled: 1,
        // The switches are ours alone (`HelperApp`).
        command_line_args_disabled: 1,
        // Where the engine puts its own files; the client makes it and removes it. Nothing of a
        // page goes there (`browser::pages_context`).
        root_cache_path: text(&start.profile),
        locale: text(&start.language),
        accept_language_list: text(&start.language),
        log_severity: LogSeverity::DISABLE,
        ..Default::default()
    };
    if initialize(
        Some(main_args),
        Some(&settings),
        Some(&mut app),
        sandbox_info,
    ) != 1
    {
        let why = Refusal::Engine {
            code: get_exit_code(),
        };
        let _ = to_host.send(&ToHost::CannotStart { why }, &[], None);
        return 3;
    }
    link::start(to_host);
    run_message_loop();
    browser::forget_context();
    shutdown();
    link::finish();
    0
}

#[cfg(windows)]
mod bootstrap {
    use cef::{MainArgs, sys};

    fn entry(sandbox_info: *mut u8) -> i32 {
        // SAFETY: a plain call for the handle of the program itself.
        let instance = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null())
        };
        let instance = sys::HINSTANCE(instance.cast());
        crate::run(&MainArgs { instance }, sandbox_info)
    }

    /// What `bootstrap.exe` calls.
    #[unsafe(no_mangle)]
    pub extern "C" fn RunWinMain(
        _instance: sys::HINSTANCE,
        _command_line: *const u16,
        _show: i32,
        sandbox_info: *mut u8,
        _version: *mut u8,
    ) -> i32 {
        entry(sandbox_info)
    }

    /// What `bootstrapc.exe`, the same with a console, calls.
    #[unsafe(no_mangle)]
    pub extern "C" fn RunConsoleMain(
        _argc: i32,
        _argv: *const *const u8,
        sandbox_info: *mut u8,
        _version: *mut u8,
    ) -> i32 {
        entry(sandbox_info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(arguments: &[&str]) -> bool {
        Start::read(arguments.iter().map(|a| a.to_string())).is_some()
    }

    #[test]
    fn only_the_clients_own_arguments_start_it() {
        let good = [
            "--pylon-channel=3",
            "--pylon-profile=/p",
            "--pylon-language=en",
        ];
        assert!(read(&good));
        assert!(!read(&good[..2]));
        assert!(!read(&[]));
        for more in [
            "--no-sandbox",
            "--pylon-channel=4",
            "--remote-debugging-port=1",
            "x",
        ] {
            assert!(!read(&[&good[..], &[more]].concat()), "{more}");
        }
    }
}
