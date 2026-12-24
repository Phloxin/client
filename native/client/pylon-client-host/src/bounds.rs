// Where the main window was, and whether it can go back there. All positions and sizes are
// logical pixels in the desktop's coordinates.

use std::time::{Duration, Instant};

pub use pylon_call_api::WindowBounds;

/// How long the window must be left alone before its bounds are saved.
pub const SAVE_AFTER: Duration = Duration::from_millis(400);
/// The size of a window that has none saved.
pub const DEFAULT_SIZE: (u32, u32) = (1280, 800);
/// The least of a window that must lie on a display for the user to get hold of it.
pub const MIN_ON_SCREEN: (u32, u32) = (200, 80);

/// The part of a display that panels and the taskbar leave free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// How to open the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartBounds {
    /// None: centred on the primary display, or wherever the compositor puts it.
    pub position: Option<(i32, i32)>,
    pub size: (u32, u32),
    pub maximized: bool,
}

impl StartBounds {
    pub const DEFAULT: Self = Self {
        position: None,
        size: DEFAULT_SIZE,
        maximized: false,
    };
}

/// How to open a window that was at `saved`, on the displays there are now. A window of which less
/// than `MIN_ON_SCREEN` would show on any one of them opens with the defaults. `positioned` is false
/// on Wayland, where a window cannot say where it goes: then only its size and whether it was
/// maximised come back.
pub fn restore(saved: Option<WindowBounds>, areas: &[WorkArea], positioned: bool) -> StartBounds {
    let Some(saved) = saved else {
        return StartBounds::DEFAULT;
    };
    let reachable = if positioned {
        areas.iter().any(|area| shows_on(&saved, area))
    } else {
        saved.width >= MIN_ON_SCREEN.0 && saved.height >= MIN_ON_SCREEN.1
    };
    if !reachable {
        return StartBounds::DEFAULT;
    }
    StartBounds {
        position: positioned.then_some((saved.x, saved.y)),
        size: (saved.width, saved.height),
        maximized: saved.maximized,
    }
}

fn shows_on(window: &WindowBounds, area: &WorkArea) -> bool {
    let shared = |a: i32, a_len: u32, b: i32, b_len: u32| {
        let end = (i64::from(a) + i64::from(a_len)).min(i64::from(b) + i64::from(b_len));
        end - i64::from(a.max(b))
    };
    shared(window.x, window.width, area.x, area.width) >= i64::from(MIN_ON_SCREEN.0)
        && shared(window.y, window.height, area.y, area.height) >= i64::from(MIN_ON_SCREEN.1)
}

/// Decides when bounds are saved: once the window has been left alone for `SAVE_AFTER`, and at the
/// close.
#[derive(Debug, Default)]
pub struct BoundsSaver {
    saved: Option<WindowBounds>,
    waiting: Option<(WindowBounds, Instant)>,
}

impl BoundsSaver {
    /// `saved` is what the settings hold.
    pub fn new(saved: Option<WindowBounds>) -> Self {
        Self {
            saved,
            waiting: None,
        }
    }

    /// The window moved, or changed its size or whether it is maximised. A minimised window has
    /// made-up bounds: give None for it, and what was there before counts. Returns when to ask
    /// `due`, if there is something to save.
    pub fn changed(&mut self, bounds: Option<WindowBounds>, now: Instant) -> Option<Instant> {
        if let Some(bounds) = bounds {
            self.waiting = (self.saved != Some(bounds)).then_some((bounds, now + SAVE_AFTER));
        }
        self.waiting.map(|(_, at)| at)
    }

    /// The bounds to save now, once.
    pub fn due(&mut self, now: Instant) -> Option<WindowBounds> {
        self.waiting
            .take_if(|(_, at)| *at <= now)
            .map(|(bounds, _)| {
                self.saved = Some(bounds);
                bounds
            })
    }

    /// The bounds that still wait, for the moment the window closes.
    pub fn flush(&mut self) -> Option<WindowBounds> {
        let (bounds, _) = self.waiting.take()?;
        self.saved = Some(bounds);
        Some(bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: WorkArea = WorkArea {
        x: -1920,
        y: 0,
        width: 1920,
        height: 1040,
    };
    const MAIN: WorkArea = WorkArea {
        x: 0,
        y: 0,
        width: 2560,
        height: 1400,
    };

    fn at(x: i32, y: i32) -> WindowBounds {
        WindowBounds {
            x,
            y,
            width: 1000,
            height: 700,
            maximized: false,
        }
    }

    fn comes_back(bounds: WindowBounds, areas: &[WorkArea]) -> bool {
        let start = restore(Some(bounds), areas, true);
        if start == StartBounds::DEFAULT {
            return false;
        }
        assert_eq!(start.position, Some((bounds.x, bounds.y)));
        assert_eq!(start.size, (bounds.width, bounds.height));
        true
    }

    #[test]
    fn a_window_comes_back_only_while_200_by_80_of_it_shows() {
        for (bounds, shows) in [
            (at(100, 100), true),
            (at(2360, 1320), true),
            (at(2361, 1320), false),
            (at(2360, 1321), false),
            (at(-800, -620), true),
            (at(-801, 0), false),
            (at(0, -621), false),
            (at(i32::MAX, i32::MIN), false),
        ] {
            assert_eq!(comes_back(bounds, &[MAIN]), shows, "{bounds:?}");
        }
    }

    #[test]
    fn a_window_on_a_display_that_is_gone_opens_with_the_defaults() {
        let bounds = at(-1500, 200);
        assert!(comes_back(bounds, &[MAIN, LEFT]));
        assert!(!comes_back(bounds, &[MAIN]));
        assert!(!comes_back(bounds, &[]));
    }

    #[test]
    fn two_slivers_on_two_displays_do_not_add_up() {
        let bounds = WindowBounds {
            width: 300,
            ..at(-150, 100)
        };
        assert!(!comes_back(bounds, &[LEFT, MAIN]));
    }

    #[test]
    fn a_window_smaller_than_the_least_that_must_show_does_not_come_back() {
        let bounds = WindowBounds {
            width: 199,
            ..at(100, 100)
        };
        assert!(!comes_back(bounds, &[MAIN]));
        assert_eq!(restore(Some(bounds), &[], false), StartBounds::DEFAULT);
    }

    #[test]
    fn a_maximised_window_comes_back_maximised_over_the_size_it_returns_to() {
        let bounds = WindowBounds {
            maximized: true,
            ..at(100, 100)
        };
        assert_eq!(
            restore(Some(bounds), &[MAIN], true),
            StartBounds {
                position: Some((100, 100)),
                size: (1000, 700),
                maximized: true
            }
        );
    }

    #[test]
    fn without_positions_the_size_comes_back_whatever_the_displays() {
        let bounds = WindowBounds {
            maximized: true,
            ..at(9000, 9000)
        };
        assert_eq!(
            restore(Some(bounds), &[], false),
            StartBounds {
                position: None,
                size: (1000, 700),
                maximized: true
            }
        );
    }

    #[test]
    fn nothing_saved_opens_with_the_defaults() {
        assert_eq!(restore(None, &[MAIN], true), StartBounds::DEFAULT);
    }

    #[test]
    fn bounds_are_saved_once_after_the_window_was_left_alone() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut saver = BoundsSaver::new(None);
        assert_eq!(saver.changed(Some(at(1, 1)), ms(0)), Some(ms(400)));
        assert_eq!(saver.changed(Some(at(2, 2)), ms(300)), Some(ms(700)));
        assert_eq!(saver.due(ms(699)), None);
        assert_eq!(saver.due(ms(700)), Some(at(2, 2)));
        assert_eq!(saver.due(ms(900)), None);
    }

    #[test]
    fn a_window_moved_back_to_where_it_was_saved_needs_no_saving() {
        let now = Instant::now();
        let mut saver = BoundsSaver::new(Some(at(1, 1)));
        assert!(saver.changed(Some(at(2, 2)), now).is_some());
        assert_eq!(saver.changed(Some(at(1, 1)), now), None);
        assert_eq!(saver.flush(), None);
    }

    #[test]
    fn a_minimised_window_keeps_the_bounds_it_had_and_the_close_saves_them() {
        let now = Instant::now();
        let mut saver = BoundsSaver::new(None);
        saver.changed(Some(at(5, 5)), now);
        saver.changed(None, now + Duration::from_millis(100));
        assert_eq!(saver.flush(), Some(at(5, 5)));
        assert_eq!(saver.flush(), None);
    }
}
