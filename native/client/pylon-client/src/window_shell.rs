// What every window beside the main one has in common: its size, its frame, that closing it puts what
// it shows back where it was, and following the model into fullscreen and out of it.
//
// Used by the stage's window (`pop_out.rs`) and those of activities and videos (`app/popouts.rs`).

use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, Bounds, Context, Render, SharedString, Task, TitlebarOptions, Window,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowHandle, WindowOptions,
    point, prelude::*, px, size,
};
use pylon_client_host::program::APP_ID;

pub(crate) const WIDTH: f32 = 960.0;
pub(crate) const HEIGHT: f32 = 600.0;
pub(crate) const MIN_WIDTH: f32 = 360.0;
pub(crate) const MIN_HEIGHT: f32 = 240.0;
/// How far a window lies from the one that was opened before it.
const CASCADE: f32 = 32.0;
const CASCADED: usize = 6;

/// A window in the middle of the screen. `nth` moves it away from those that are there already.
pub(crate) fn options(
    title: SharedString,
    background: WindowBackgroundAppearance,
    nth: usize,
    cx: &App,
) -> WindowOptions {
    let mut bounds = Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx);
    let away = px(CASCADE * (nth % CASCADED) as f32);
    bounds.origin += point(away, away);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
        window_background: background,
        window_decorations: Some(WindowDecorations::Server),
        app_id: Some(APP_ID.to_string()),
        titlebar: Some(TitlebarOptions {
            title: Some(title),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Opens a window. `closes` is called when the user or the system closes it, right before it goes.
pub(crate) fn open<V: 'static + Render>(
    options: WindowOptions,
    closes: impl Fn(&mut App) + 'static,
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
    cx: &mut App,
) -> Task<Result<WindowHandle<V>, String>> {
    let title = options.titlebar.as_ref().and_then(|bar| bar.title.clone());
    let opening = cx.open_window(options, move |window, cx| {
        window.set_window_title(&title.unwrap_or_default());
        window.on_window_should_close(cx, move |_, cx| {
            closes(cx);
            true
        });
        cx.new(|cx| build(window, cx))
    });
    cx.spawn(async move |_| opening.await.map_err(|error| error.to_string()))
}

/// A window that is open.
#[derive(Clone, Copy)]
pub(crate) struct Held {
    window: AnyWindowHandle,
    /// The system is closing it: it is not to be removed a second time.
    closing: bool,
}

impl Held {
    pub(crate) fn new(window: impl Into<AnyWindowHandle>) -> Self {
        Self {
            window: window.into(),
            closing: false,
        }
    }

    pub(crate) fn handle(self) -> AnyWindowHandle {
        self.window
    }

    pub(crate) fn is_closing(&mut self) {
        self.closing = true;
    }

    /// Takes the window away. Not at once: what asked for it may be a press in this very window,
    /// which cannot be reached before that is dealt with.
    pub(crate) fn close(self, cx: &mut App) {
        if self.closing {
            return;
        }
        cx.defer(move |cx| {
            let _ = self
                .window
                .update(cx, |_, window, _| window.remove_window());
        });
    }

    pub(crate) fn bring_to_front(self, cx: &mut App) {
        cx.defer(move |cx| {
            let _ = self
                .window
                .update(cx, |_, window, _| window.activate_window());
        });
    }
}

/// How long the system has to do what was asked before it is asked again.
const PATIENCE: Duration = Duration::from_secs(1);

/// Keeps a window as the model wants it. A window changes some time after it was asked to, so that is
/// waited for: a second request would undo the first. And it can be changed from outside, by a
/// shortcut of the desktop, which the model is to be told.
#[derive(Default)]
pub(crate) struct FollowsFullscreen {
    /// What was asked for, and until when that is waited for.
    asked: Option<(bool, Instant)>,
    /// What was reported to the model from outside, and until when that is waited for.
    told: Option<(bool, Instant)>,
    was: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Follow {
    Nothing,
    /// The window is to be changed over.
    Toggle,
    /// It is fullscreen, or not any more, and nobody here asked for that.
    Tell(bool),
}

impl FollowsFullscreen {
    pub(crate) fn with_initial(was: bool) -> Self {
        Self {
            asked: None,
            told: None,
            was,
        }
    }

    pub(crate) fn step(&mut self, wanted: bool, is: bool, now: Instant) -> Follow {
        let moved = std::mem::replace(&mut self.was, is) != is;
        let was_asked = match self.asked {
            Some((to, until)) if is != to && now < until => return Follow::Nothing,
            Some(_) => {
                self.asked = None;
                true
            }
            None => false,
        };
        match self.told {
            Some((to, until)) if is == to && wanted != to && now < until => {
                return Follow::Nothing;
            }
            Some(_) => self.told = None,
            None => {}
        }
        if !was_asked && moved && is != wanted {
            self.told = Some((is, now + PATIENCE));
            return Follow::Tell(is);
        }
        if is == wanted {
            return Follow::Nothing;
        }
        self.asked = Some((wanted, now + PATIENCE));
        Follow::Toggle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_asked_once_and_what_changes_meanwhile_is_done_after() {
        let start = Instant::now();
        let mut follows = FollowsFullscreen::default();
        assert_eq!(follows.step(false, false, start), Follow::Nothing);
        assert_eq!(follows.step(true, false, start), Follow::Toggle);
        assert_eq!(follows.step(true, false, start), Follow::Nothing);
        // Taken back before the window got there: it gets there, and only then goes back.
        assert_eq!(follows.step(false, false, start), Follow::Nothing);
        assert_eq!(follows.step(false, true, start), Follow::Toggle);
        assert_eq!(follows.step(false, false, start), Follow::Nothing);
        assert_eq!(follows.step(false, false, start), Follow::Nothing);
    }

    #[test]
    fn a_window_changed_from_outside_is_told_and_not_changed_back() {
        let start = Instant::now();
        let mut follows = FollowsFullscreen::default();
        assert_eq!(follows.step(false, true, start), Follow::Tell(true));
        // A second frame before the deferred model update must not toggle back.
        assert_eq!(
            follows.step(false, true, start + Duration::from_millis(16)),
            Follow::Nothing
        );
        assert_eq!(follows.step(true, true, start), Follow::Nothing);
        assert_eq!(follows.step(true, false, start), Follow::Tell(false));
        assert_eq!(
            follows.step(true, false, start + Duration::from_millis(16)),
            Follow::Nothing
        );
        assert_eq!(follows.step(false, false, start), Follow::Nothing);
    }

    #[test]
    fn an_outside_change_not_adopted_by_the_model_is_reconciled_after_patience() {
        let start = Instant::now();
        let mut follows = FollowsFullscreen::default();
        assert_eq!(follows.step(false, true, start), Follow::Tell(true));
        assert_eq!(follows.step(false, true, start + PATIENCE), Follow::Toggle);
    }

    #[test]
    fn a_system_that_does_nothing_is_asked_again_later() {
        let start = Instant::now();
        let mut follows = FollowsFullscreen::default();
        assert_eq!(follows.step(true, false, start), Follow::Toggle);
        assert_eq!(follows.step(true, false, start + PATIENCE), Follow::Toggle);
    }
}
