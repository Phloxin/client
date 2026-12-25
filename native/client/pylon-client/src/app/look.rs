// The look of the window as the settings have it: the theme, how much of the desktop shows through,
// and what the window tells the system about what is behind it.

use std::cell::Cell;

use gpui::{Context, WindowBackgroundAppearance};
use pylon_call_api::{AppearanceSettings, ThemeId, UiFont};
use pylon_ui::theme::{self, Look, Theme, Typeface};

use super::ClientApp;

pub fn look_of(appearance: &AppearanceSettings) -> Look {
    Look {
        theme: theme_of(appearance.theme),
        gradients: appearance.gradients,
        shadows: appearance.shadows,
        opacity: (appearance.transparent).then(|| appearance.opacity.clamp(10, 100)),
        typeface: match appearance.font {
            UiFont::Inter => Typeface::Inter,
            UiFont::System => Typeface::System,
        },
    }
}

pub fn theme_of(id: ThemeId) -> Theme {
    match id {
        ThemeId::Studio => Theme::Studio,
        ThemeId::Daylight => Theme::Daylight,
        ThemeId::Midnight => Theme::Midnight,
        ThemeId::Aurora => Theme::Aurora,
        ThemeId::Mocha => Theme::Mocha,
        ThemeId::Terra => Theme::Terra,
        ThemeId::Frappe => Theme::Frappe,
        ThemeId::Dracula => Theme::Dracula,
        ThemeId::RosePine => Theme::RosePine,
        ThemeId::Gruvbox => Theme::Gruvbox,
    }
}

/// What the window has behind it. It is see-through in both cases, for the video that is shown under
/// it: this chooses whether the system blurs what lies behind (Acrylic on Windows 11), which some
/// desktops on Linux do and others do not.
pub fn behind(look: &Look) -> WindowBackgroundAppearance {
    if look.opacity.is_some() {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Transparent
    }
}

/// When a window that was solid begins to show the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeeThroughChange {
    AtOnce,
    /// Only a new window can; the one that is there stays solid.
    AtRestart,
}

impl SeeThroughChange {
    /// On Windows 11 GPUI gives a solid window an accent policy that it does not take back for the
    /// Acrylic, which then comes out nearly black. The other way it takes the Acrylic away and sets
    /// the policy a solid window has from the start.
    pub const fn on(windows: bool) -> Self {
        if windows {
            Self::AtRestart
        } else {
            Self::AtOnce
        }
    }

    /// The look to draw a window in that is there and drawn as `drawn`, where the settings say
    /// `wanted`.
    pub fn applied(self, wanted: Look, drawn: Look) -> Look {
        if self.waits(wanted, drawn) {
            Look {
                opacity: None,
                ..wanted
            }
        } else {
            wanted
        }
    }

    /// Whether the window stays solid until the next start, though `wanted` shows the desktop.
    pub fn waits(self, wanted: Look, drawn: Look) -> bool {
        self == Self::AtRestart && wanted.opacity.is_some() && drawn.opacity.is_none()
    }
}

thread_local! {
    static CHANGE: Cell<SeeThroughChange> = const { Cell::new(SeeThroughChange::on(cfg!(windows))) };
}

/// Has this thread's window follow another system's rule, to show and to test it.
pub fn set_see_through_change(change: SeeThroughChange) {
    CHANGE.set(change);
}

/// Whether the settings ask for a see-through window, and this one is solid until the program starts
/// again.
pub fn needs_restart(appearance: &AppearanceSettings) -> bool {
    CHANGE.get().waits(look_of(appearance), theme::look())
}

impl ClientApp {
    /// Draws everything as the settings say from the next frame on, as far as the window that is
    /// there can.
    pub(super) fn follow_look(&self, cx: &mut Context<Self>) {
        let drawn = theme::look();
        let wanted = look_of(&self.model.core.settings.appearance);
        let look = CHANGE.get().applied(wanted, drawn);
        let before = behind(&drawn);
        if !theme::set_look(look) {
            return;
        }
        self.push_web_theme();
        cx.refresh_windows();
        let behind = behind(&look);
        if let Some(window) = self.desk.window.filter(|_| behind != before) {
            // The window may be the one that is being updated, or still be opening.
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, _| {
                    window.set_background_appearance(behind);
                });
            });
        }
    }
}

#[cfg(test)]
mod tests;
