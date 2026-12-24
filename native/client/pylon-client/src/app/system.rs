//! What the program reads of the system it runs on: its name, its time zone and how it writes the
//! time of day, and where downloads go.

use std::path::PathBuf;

use pylon_client_state::{HostChange, TimeZone};

/// Which build this is, as other people see it: "0.1.0 (Linux)".
pub(super) fn version_label() -> String {
    let system = if cfg!(windows) { "Windows" } else { "Linux" };
    format!("{} ({system})", env!("CARGO_PKG_VERSION"))
}

type ReadZone = Box<dyn Fn() -> Result<TimeZone, String>>;

/// The system's clock settings, to be read again now and then: the user can change them while the
/// program runs.
pub(super) struct Clock {
    zone: ReadZone,
    /// That the zone cannot be read was said.
    told: bool,
}

impl Clock {
    pub(super) fn of_system() -> Self {
        // `jiff` keeps the zone it found for five minutes, so another one set in the system shows
        // here up to that much later, however often it is asked for.
        Self::with_zone(|| TimeZone::try_system().map_err(|err| err.to_string()))
    }

    pub(super) fn with_zone(zone: impl Fn() -> Result<TimeZone, String> + 'static) -> Self {
        Self {
            zone: Box::new(zone),
            told: false,
        }
    }

    /// The settings as they are now, for the model. A zone that cannot be read is left out: the
    /// model keeps the one it has, which is UTC until it is told of another.
    pub(super) fn read(&mut self) -> Vec<HostChange> {
        let mut read = vec![HostChange::TwelveHour(platform::writes_12_hours())];
        match (self.zone)() {
            Ok(zone) => read.push(HostChange::Zone(zone)),
            Err(err) if !self.told => {
                self.told = true;
                tracing::warn!(%err, "the system's time zone cannot be read: times are in UTC, or in the zone known before");
            }
            Err(_) => {}
        }
        read
    }
}

/// Where a save dialog starts.
#[allow(dead_code)] // Called with the save dialog, which the views open.
pub(super) fn downloads_folder() -> PathBuf {
    let folder = platform::downloads_folder();
    if folder.is_dir() {
        folder
    } else {
        std::env::home_dir().unwrap_or_default()
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    pub(super) fn writes_12_hours() -> bool {
        // The first that is set to something counts.
        ["LC_ALL", "LC_TIME", "LANG"]
            .into_iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|locale| !locale.is_empty())
            .is_some_and(|locale| locale_writes_12_hours(&locale))
    }

    pub(super) fn downloads_folder() -> PathBuf {
        let home = std::env::home_dir().unwrap_or_default();
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
        downloads_of(&dirs, &home)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;

    /// "12-hour or 24-hour": "0" or "1".
    const LOCALE_ITIME: u32 = 0x23;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocaleInfoEx(name: *const u16, kind: u32, data: *mut u16, room: i32) -> i32;
    }

    pub(super) fn writes_12_hours() -> bool {
        let mut answer = [0_u16; 8];
        // SAFETY: no name means the user's own locale, and `answer` has the room it is said to.
        let written = unsafe {
            GetLocaleInfoEx(
                std::ptr::null(),
                LOCALE_ITIME,
                answer.as_mut_ptr(),
                answer.len() as i32,
            )
        };
        written > 0 && answer[0] == u16::from(b'0')
    }

    pub(super) fn downloads_folder() -> PathBuf {
        std::env::home_dir().unwrap_or_default().join("Downloads")
    }
}

/// The territories whose people write 12 hours.
#[cfg(any(target_os = "linux", test))]
const TERRITORIES_WITH_12_HOURS: &str = "US CA AU NZ PH IN PK BD MY SG HK TW KR CO DO PA PR VE \
    MX EG SA AE BH IQ JO KW LB LY OM QA SD SY YE JM TT BS BB BM GU VI";

/// A locale as the environment names it: "en_US.UTF-8", "fr_CA@euro", "C".
#[cfg(any(target_os = "linux", test))]
fn locale_writes_12_hours(locale: &str) -> bool {
    let name = locale.split(['.', '@']).next().unwrap_or_default();
    let Some((language, territory)) = name.split_once('_') else {
        return false;
    };
    TERRITORIES_WITH_12_HOURS
        .split_whitespace()
        .any(|with| with == territory)
        && !(language == "fr" && territory == "CA")
}

/// The downloads folder in the text of `user-dirs.dirs`, else the usual one.
#[cfg(target_os = "linux")]
fn downloads_of(user_dirs: &str, home: &std::path::Path) -> PathBuf {
    user_dirs
        .lines()
        .filter_map(|line| line.trim().strip_prefix("XDG_DOWNLOAD_DIR="))
        .map(|value| value.trim().trim_matches('"'))
        .find_map(|value| match value.strip_prefix("$HOME/") {
            Some(below) => Some(home.join(below)),
            None => Some(PathBuf::from(value)).filter(|path| path.is_absolute()),
        })
        .unwrap_or_else(|| home.join("Downloads"))
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{Arc, Mutex},
        time::Instant,
    };

    use pylon_client_state::ClientModel;

    use super::*;

    #[test]
    fn a_locales_territory_says_how_many_hours_a_clock_has() {
        for with_12 in ["en_US.UTF-8", "en_AU", "ar_EG.UTF-8", "en_CA", "en_IN@x"] {
            assert!(locale_writes_12_hours(with_12), "{with_12}");
        }
        for with_24 in [
            "sv_SE.UTF-8",
            "en_GB.UTF-8",
            "fr_CA.UTF-8",
            "C",
            "C.UTF-8",
            "POSIX",
            "",
        ] {
            assert!(!locale_writes_12_hours(with_24), "{with_24}");
        }
    }

    #[test]
    fn a_zone_that_cannot_be_read_leaves_utc_and_is_said_once() {
        #[derive(Clone, Default)]
        struct Log(Arc<Mutex<Vec<u8>>>);
        impl io::Write for Log {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let mut model = ClientModel::new();
        let mut clock = Clock::with_zone(|| Err("no such zone".into()));
        tracing::subscriber::with_default(subscriber, || {
            for _ in 0..3 {
                for change in clock.read() {
                    let _ = model.host(change, Instant::now());
                }
            }
        });
        assert_eq!(model.host.zone, TimeZone::UTC);
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert_eq!(log.matches("no such zone").count(), 1, "{log}");
    }

    #[test]
    fn the_systems_own_zone_is_the_one_told() {
        let told = Clock::of_system()
            .read()
            .into_iter()
            .find_map(|change| match change {
                HostChange::Zone(zone) => Some(zone),
                _ => None,
            });
        assert_eq!(told, TimeZone::try_system().ok());
    }

    // The file this reads is Linux's, and so is what counts as an absolute path in it.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_downloads_folder_is_the_one_the_desktop_names() {
        use std::path::Path;

        let home = Path::new("/home/me");
        let named = "# written by xdg\nXDG_MUSIC_DIR=\"$HOME/m\"\nXDG_DOWNLOAD_DIR=\"$HOME/dl\"\n";
        assert_eq!(downloads_of(named, home), home.join("dl"));
        assert_eq!(
            downloads_of("XDG_DOWNLOAD_DIR=\"/data/dl\"", home),
            Path::new("/data/dl")
        );
        for none in ["", "XDG_DOWNLOAD_DIR=\"relative\""] {
            assert_eq!(downloads_of(none, home), home.join("Downloads"));
        }
    }

    #[test]
    fn the_version_names_the_build_and_the_system() {
        let label = version_label();
        assert!(label.starts_with(env!("CARGO_PKG_VERSION")));
        assert!(label.ends_with(if cfg!(windows) {
            " (Windows)"
        } else {
            " (Linux)"
        }));
    }
}
