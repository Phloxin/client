//! Where the main window is, and where it opens: its bounds as GPUI has them and as the settings
//! keep them.

use gpui::{App, Bounds, Pixels, Window, WindowBounds, point, px, size};
use pylon_call_api::{NativeSettings, WindowBounds as SavedBounds};
use pylon_client_host::bounds::{StartBounds, WorkArea, restore};

/// Whether the system lets a window say where it goes. Wayland does not.
const POSITIONED: bool = cfg!(windows);

fn whole(pixels: Pixels) -> i32 {
    f32::from(pixels).round() as i32
}

fn length(pixels: Pixels) -> u32 {
    f32::from(pixels).round().max(0.0) as u32
}

/// How to open the window: where it was, unless the settings say otherwise or it would be out of
/// reach there.
pub(crate) fn to_open_at(settings: Option<&NativeSettings>, cx: &App) -> WindowBounds {
    let saved = settings
        .filter(|settings| settings.general.retain_window_bounds)
        .and_then(|settings| settings.window_bounds);
    let areas: Vec<WorkArea> = cx
        .displays()
        .iter()
        .map(|display| {
            let area = display.visible_bounds();
            WorkArea {
                x: whole(area.origin.x),
                y: whole(area.origin.y),
                width: length(area.size.width),
                height: length(area.size.height),
            }
        })
        .collect();
    let StartBounds {
        position,
        size: (width, height),
        maximized,
    } = restore(saved, &areas, POSITIONED);
    let size = size(px(width as f32), px(height as f32));
    let bounds = match position {
        Some((x, y)) => Bounds::new(point(px(x as f32), px(y as f32)), size),
        None => Bounds::centered(None, size, cx),
    };
    if maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    }
}

/// Where the window is now, for the settings. `None` while it is minimised.
pub(crate) fn of(window: &Window) -> Option<SavedBounds> {
    window
        .is_visible()
        .then(|| to_save(window.window_bounds(), POSITIONED))
}

/// A fullscreen window is kept as the window it goes back to.
fn to_save(bounds: WindowBounds, positioned: bool) -> SavedBounds {
    let maximized = matches!(bounds, WindowBounds::Maximized(_));
    let bounds = bounds.get_bounds();
    let at = |place| if positioned { whole(place) } else { 0 };
    SavedBounds {
        x: at(bounds.origin.x),
        y: at(bounds.origin.y),
        width: length(bounds.size.width),
        height: length(bounds.size.height),
        maximized,
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    fn settings(retain: bool, saved: SavedBounds) -> NativeSettings {
        let mut settings = NativeSettings {
            window_bounds: Some(saved),
            ..NativeSettings::default()
        };
        settings.general.retain_window_bounds = retain;
        settings
    }

    const SAVED: SavedBounds = SavedBounds {
        x: 0,
        y: 0,
        width: 900,
        height: 700,
        maximized: true,
    };

    #[gpui::test]
    fn the_window_opens_as_it_was_unless_the_settings_say_not_to(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let size_of = |bounds: WindowBounds| {
                let size = bounds.get_bounds().size;
                (length(size.width), length(size.height))
            };
            let restored = to_open_at(Some(&settings(true, SAVED)), cx);
            assert!(matches!(restored, WindowBounds::Maximized(_)));
            assert_eq!(size_of(restored), (900, 700));

            for anew in [Some(settings(false, SAVED)), None] {
                let anew = to_open_at(anew.as_ref(), cx);
                assert!(matches!(anew, WindowBounds::Windowed(_)));
                assert_eq!(size_of(anew), (1280, 800));
            }
        });
    }

    #[test]
    fn a_place_is_kept_only_where_a_window_can_say_it() {
        let bounds = Bounds::new(point(px(-20.4), px(30.6)), size(px(800.0), px(600.0)));
        let kept = to_save(WindowBounds::Windowed(bounds), true);
        assert_eq!((kept.x, kept.y, kept.maximized), (-20, 31, false));
        let kept = to_save(WindowBounds::Maximized(bounds), false);
        assert_eq!(
            (kept.x, kept.y, kept.width, kept.maximized),
            (0, 0, 800, true)
        );
        assert!(!to_save(WindowBounds::Fullscreen(bounds), true).maximized);
    }
}
