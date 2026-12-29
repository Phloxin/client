// The time of the last input to the desktop session, which Windows keeps itself.

use std::time::Duration;

use windows::Win32::{
    System::SystemInformation::GetTickCount,
    UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
};

pub(super) struct IdleTime;

impl IdleTime {
    pub(super) fn start() -> Self {
        Self
    }

    pub(super) fn idle_for(&self) -> Option<Duration> {
        let mut last = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `last` is a `LASTINPUTINFO` that says its own size and outlives the call.
        if !unsafe { GetLastInputInfo(&mut last) }.as_bool() {
            return None;
        }
        // SAFETY: it takes nothing and cannot fail.
        let now = unsafe { GetTickCount() };
        Some(between(last.dwTime, now))
    }
}

/// Both in milliseconds since the computer started, which begin again at 0 every 49.7 days.
fn between(last: u32, now: u32) -> Duration {
    // A program that makes input up may give it a time slightly ahead of the clock.
    const AHEAD_MAX: u32 = 60_000;
    let passed = now.wrapping_sub(last);
    if passed > u32::MAX - AHEAD_MAX {
        return Duration::ZERO;
    }
    Duration::from_millis(passed.into())
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;
    use crate::attention::windows::desktop;

    #[test]
    fn the_time_since_the_last_input_goes_on_where_the_systems_clock_begins_again() {
        assert_eq!(between(1_000, 6_000), Duration::from_secs(5));
        assert_eq!(between(u32::MAX - 999, 4_000), Duration::from_secs(5));
        assert_eq!(between(7, 7), Duration::ZERO);
        // An input whose time is a little ahead, also across the clock's end.
        assert_eq!(between(1_020, 1_000), Duration::ZERO);
        assert_eq!(between(10, u32::MAX - 10), Duration::ZERO);
        // Thirty days are thirty days.
        let days = 30 * 24 * 3600 * 1000;
        assert_eq!(between(5, 5 + days), Duration::from_millis(days.into()));
    }

    #[test]
    fn idle_seconds_rise_while_nothing_is_touched_and_an_input_ends_them() {
        let test = "idle_seconds_rise_while_nothing_is_touched_and_an_input_ends_them";
        let Some(_turn) = desktop::turn(test) else {
            return;
        };
        let idle = IdleTime::start();
        // Somebody may touch the computer meanwhile.
        let risen = (0..5).any(|_| {
            let before = idle.idle_for().unwrap();
            thread::sleep(Duration::from_secs(2));
            idle.idle_for().unwrap() >= before + Duration::from_millis(1_900)
        });
        assert!(risen);
        assert!(idle.idle_for().unwrap() >= Duration::from_millis(1_900));
        desktop::make_an_input_up();
        assert!(idle.idle_for().unwrap() < Duration::from_secs(1));
    }
}
