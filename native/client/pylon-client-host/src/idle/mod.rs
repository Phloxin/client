// How long the user has given no input to the computer, whichever program had it.

use std::time::Duration;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
use windows as platform;

#[cfg(all(test, target_os = "linux"))]
pub(crate) use linux::test_compositor;

/// Follows the user's input until it is dropped.
pub struct IdleTime(platform::IdleTime);

impl IdleTime {
    /// On Wayland, call it after GPUI's application is made: GPUI takes the connection that some
    /// desktops hand to a program they start.
    pub fn start() -> Self {
        Self(platform::IdleTime::start())
    }

    /// The time since the last input, off by a few seconds at most, and 0 while there is some.
    /// None when this desktop does not say: then only input to this program can be counted. Does
    /// not block.
    pub fn idle_for(&self) -> Option<Duration> {
        self.0.idle_for()
    }
}
