//! Desktop notifications: the gate an event passes before one is shown, and which are on the
//! desktop, so that one is replaced or taken away by its key. The host shows them, always silent
//! and never asking to break through the desktop's own Do Not Disturb.

use pylon_call_api::{Cue, NotificationRow, NotificationSettings, SoundState};
use pylon_chat_api::{NotificationSpec, NotificationTarget};
use pylon_markdown::clip_text;

use super::attention::{Attention, AttentionEffect};
use super::popups::Popup;

/// The longest key, in UTF-16 units.
pub const KEY_MAX: usize = 100;
/// The longest title, in characters as a person sees them.
pub const NOTIFICATION_TITLE_MAX: usize = 120;
/// The longest body, in characters as a person sees them.
pub const NOTIFICATION_BODY_MAX: usize = 300;
/// The most notifications remembered as on the desktop.
pub const LIVE_MAX: usize = 50;
/// How long the settings page says what its test did.
pub const TEST_NOTE_MS: u64 = 8_000;

const TEST_KEY: &str = "test";
const TEST_TITLE: &str = "Pylon";
const TEST_BODY: &str = "This is a test notification.";

/// A notification held to what the desktop is given: `None` when its key or title cannot be used.
/// The body is trimmed and cut.
pub fn check_notification(spec: NotificationSpec) -> Option<NotificationSpec> {
    let key_fits = !spec.key.is_empty() && spec.key.encode_utf16().count() <= KEY_MAX;
    let title_fits =
        !spec.title.is_empty() && clip_text(&spec.title, NOTIFICATION_TITLE_MAX) == spec.title;
    (key_fits && title_fits).then(|| NotificationSpec {
        body: clip_text(spec.body.trim(), NOTIFICATION_BODY_MAX),
        ..spec
    })
}

/// What became of a request to show a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowResult {
    Shown,
    /// The window has the focus.
    Focused,
    Unsupported,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyEffect {
    Show {
        /// Tells this one from others under the same key.
        serial: u64,
        spec: NotificationSpec,
    },
    Close {
        serial: u64,
        key: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Live {
    key: String,
    serial: u64,
    target: Option<NotificationTarget>,
}

/// The notifications on the desktop, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Notifier {
    live: Vec<Live>,
    last_serial: u64,
    replaces_in_place: bool,
}

impl Notifier {
    /// `replaces_in_place`: whether showing under a key takes the old one's place by itself. When
    /// it does not, the old one is closed first.
    pub fn new(replaces_in_place: bool) -> Self {
        Self {
            replaces_in_place,
            ..Self::default()
        }
    }

    fn take(&mut self, key: &str) -> Option<Live> {
        let at = self.live.iter().position(|live| live.key == key)?;
        Some(self.live.remove(at))
    }

    /// Shows a notification, unless the window has the focus and the request does not force it.
    pub fn show(
        &mut self,
        spec: NotificationSpec,
        supported: bool,
        focused: bool,
    ) -> (ShowResult, Vec<NotifyEffect>) {
        let Some(spec) = check_notification(spec) else {
            return (ShowResult::Invalid, Vec::new());
        };
        if !supported {
            return (ShowResult::Unsupported, Vec::new());
        }
        if !spec.force && focused {
            return (ShowResult::Focused, Vec::new());
        }
        let mut effects = Vec::new();
        if let Some(previous) = self.take(&spec.key)
            && !self.replaces_in_place
        {
            effects.push(NotifyEffect::Close {
                serial: previous.serial,
                key: previous.key,
            });
        }
        self.last_serial += 1;
        self.live.push(Live {
            key: spec.key.clone(),
            serial: self.last_serial,
            target: spec.target.clone(),
        });
        // The oldest is forgotten, not closed.
        if self.live.len() > LIVE_MAX {
            self.live.remove(0);
        }
        effects.push(NotifyEffect::Show {
            serial: self.last_serial,
            spec,
        });
        (ShowResult::Shown, effects)
    }

    pub fn close(&mut self, key: &str) -> Option<NotifyEffect> {
        self.take(key).map(|live| NotifyEffect::Close {
            serial: live.serial,
            key: live.key,
        })
    }

    pub fn close_all(&mut self) -> Vec<NotifyEffect> {
        std::mem::take(&mut self.live)
            .into_iter()
            .map(|live| NotifyEffect::Close {
                serial: live.serial,
                key: live.key,
            })
            .collect()
    }

    /// The one now under `key`.
    pub fn current(&self, key: &str) -> Option<u64> {
        self.live
            .iter()
            .find(|live| live.key == key)
            .map(|live| live.serial)
    }

    /// The desktop says it is gone, or could not show it. A late word about one that was replaced
    /// leaves its replacement alone.
    pub fn gone(&mut self, serial: u64) {
        self.live.retain(|live| live.serial != serial);
    }

    /// One was clicked, and is gone. Returns what to open; `None` only brings the window forward,
    /// as for one that is no longer remembered.
    pub fn clicked(&mut self, serial: u64) -> Option<NotificationTarget> {
        let at = self.live.iter().position(|live| live.serial == serial)?;
        self.live.remove(at).target
    }
}

/// Why the gate held a notification back, or [`GateDecision::Ok`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateDecision {
    Unsupported,
    MasterOff,
    RowOsOff,
    RowOff,
    Dnd,
    Deafened,
    Ok,
}

/// What holds back an interruption of any kind: the row's state is Off, our status is Do Not
/// Disturb (pinned rows too), or we are deafened and the row is not pinned.
pub fn held_by(state: SoundState, deafened: bool, dnd: bool) -> Option<GateDecision> {
    if state == SoundState::Off {
        Some(GateDecision::RowOff)
    } else if dnd {
        Some(GateDecision::Dnd)
    } else if deafened && state != SoundState::Pinned {
        Some(GateDecision::Deafened)
    } else {
        None
    }
}

/// The gate, in order; the first that applies wins. Focus and the desktop's own Do Not Disturb
/// come after it.
pub fn os_notify_decision(
    supported: bool,
    master_on: bool,
    row_os: bool,
    state: SoundState,
    deafened: bool,
    dnd: bool,
) -> GateDecision {
    if !supported {
        GateDecision::Unsupported
    } else if !master_on {
        GateDecision::MasterOff
    } else if !row_os {
        GateDecision::RowOsOff
    } else {
        held_by(state, deafened, dnd).unwrap_or(GateDecision::Ok)
    }
}

/// What the settings page says after its test.
pub fn test_note(decision: GateDecision, shown: Option<ShowResult>) -> &'static str {
    match (decision, shown) {
        (GateDecision::Dnd, _) => "Not sent: your Pylon status is Do Not Disturb.",
        (GateDecision::Unsupported, _) | (_, Some(ShowResult::Unsupported)) => {
            "Not available: no notification service was found on this system."
        }
        (GateDecision::Ok, Some(ShowResult::Shown)) => {
            "Sent. If nothing appeared, your system's Do Not Disturb or Focus is holding it back."
        }
        _ => "The test notification could not be sent.",
    }
}

/// What the gate needs to know.
#[derive(Debug, Clone, Copy)]
pub struct GateContext<'a> {
    /// Whether the desktop shows notifications.
    pub supported: bool,
    pub focused: bool,
    /// Our status is Do Not Disturb.
    pub dnd: bool,
    pub deafened: bool,
    /// The host we are connected to, carried by each notification.
    pub server: &'a str,
    pub settings: &'a NotificationSettings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopEffect {
    Notify(NotifyEffect),
    Attention(AttentionEffect),
}

/// The rows that flash the taskbar button: somebody wants us in particular.
fn flashes(row: NotificationRow) -> bool {
    matches!(
        row,
        NotificationRow::DirectMessage
            | NotificationRow::Mention
            | NotificationRow::Sound(Cue::Poked | Cue::IncomingCall)
    )
}

/// The notifications and the icon together, so that what one event asks and what takes it away
/// stay in step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Desktop {
    pub notifier: Notifier,
    pub attention: Attention,
}

impl Desktop {
    pub fn new(replaces_in_place: bool) -> Self {
        Self {
            notifier: Notifier::new(replaces_in_place),
            attention: Attention::default(),
        }
    }

    /// An event of a row: flashes the button where the row does, by its state and Do Not Disturb
    /// but with its own setting, and shows the notification when the gate allows it. Returns the
    /// gate's word, so that a caller can see why nothing showed.
    pub fn raise(
        &mut self,
        popup: Popup,
        at: &GateContext<'_>,
    ) -> (GateDecision, Vec<DesktopEffect>) {
        let state = at.settings.sound_state(popup.row);
        let mut effects = Vec::new();
        if at.settings.taskbar_flash
            && flashes(popup.row)
            && held_by(state, at.deafened, at.dnd).is_none()
        {
            effects.extend(
                self.attention
                    .flash(&popup.key, at.focused)
                    .map(DesktopEffect::Attention),
            );
        }
        let decision = os_notify_decision(
            at.supported,
            at.settings.os_enabled,
            at.settings.os_row(popup.row).unwrap_or(false),
            state,
            at.deafened,
            at.dnd,
        );
        if decision == GateDecision::Ok {
            let spec = popup.into_spec(at.server);
            let (_, shown) = self.notifier.show(spec, at.supported, at.focused);
            effects.extend(shown.into_iter().map(DesktopEffect::Notify));
        }
        (decision, effects)
    }

    /// Takes a key's notification away, and the flash with it.
    pub fn close(&mut self, key: &str) -> Vec<DesktopEffect> {
        let closed = self.notifier.close(key).map(DesktopEffect::Notify);
        let settled = self.attention.settle(key).map(DesktopEffect::Attention);
        closed.into_iter().chain(settled).collect()
    }

    /// Signed out or quitting: everything goes.
    pub fn close_all(&mut self) -> Vec<DesktopEffect> {
        let mut effects: Vec<_> = self
            .notifier
            .close_all()
            .into_iter()
            .map(DesktopEffect::Notify)
            .collect();
        effects.extend(self.attention.settle_all().map(DesktopEffect::Attention));
        effects
    }

    /// The settings page's test: past the rows' rules and the focus rule, but not past a missing
    /// service, the main switch or Do Not Disturb.
    pub fn send_test(&mut self, at: &GateContext<'_>) -> (&'static str, Vec<DesktopEffect>) {
        let decision = os_notify_decision(
            at.supported,
            at.settings.os_enabled,
            true,
            SoundState::Pinned,
            false,
            at.dnd,
        );
        if decision != GateDecision::Ok {
            return (test_note(decision, None), Vec::new());
        }
        let spec = NotificationSpec {
            key: TEST_KEY.to_owned(),
            title: TEST_TITLE.to_owned(),
            body: TEST_BODY.to_owned(),
            target: None,
            force: true,
        };
        let (result, shown) = self.notifier.show(spec, at.supported, at.focused);
        (
            test_note(decision, Some(result)),
            shown.into_iter().map(DesktopEffect::Notify).collect(),
        )
    }
}
