use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use pylon_call_api::{KeyAction, StoredInputMode};

use crate::action::KeySource;

/// Deduplication window between global and focused-window deliveries of the same key action.
pub const KEY_DEDUP_WINDOW: Duration = Duration::from_millis(500);

/// Tracks keybind deduplication and push-to-talk hold state across both global and focused-window
/// sources.
#[derive(Debug, Clone, Default)]
pub struct KeyTracker {
    last_toggle: BTreeMap<KeyAction, (KeySource, Instant)>,
    ptt_held_global: bool,
    ptt_held_focused: bool,
}

/// Effect produced by a key press or release after deduplication and input-mode rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEffect {
    None,
    ToggleMute,
    ToggleDeafen,
    SetPtt(bool),
}

impl KeyTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Handles a key press from `source` at `now`.
    pub fn press(
        &mut self,
        action: KeyAction,
        source: KeySource,
        input_mode: StoredInputMode,
        in_call: bool,
        current_ptt_active: bool,
        now: Instant,
    ) -> KeyEffect {
        match action {
            KeyAction::Mute => {
                if self.is_duplicate_toggle(action, source, now) {
                    return KeyEffect::None;
                }
                self.last_toggle.insert(action, (source, now));
                KeyEffect::ToggleMute
            }
            KeyAction::Deafen => {
                if self.is_duplicate_toggle(action, source, now) {
                    return KeyEffect::None;
                }
                self.last_toggle.insert(action, (source, now));
                KeyEffect::ToggleDeafen
            }
            KeyAction::Talk => match input_mode {
                StoredInputMode::VoiceActivity => KeyEffect::None,
                StoredInputMode::PushToTalk => {
                    match source {
                        KeySource::Global => self.ptt_held_global = true,
                        KeySource::FocusedWindow => self.ptt_held_focused = true,
                    }
                    let desired = in_call && (self.ptt_held_global || self.ptt_held_focused);
                    if desired != current_ptt_active {
                        KeyEffect::SetPtt(desired)
                    } else {
                        KeyEffect::None
                    }
                }
                StoredInputMode::ToggleToTalk => {
                    if !in_call {
                        return KeyEffect::None;
                    }
                    if self.is_duplicate_toggle(action, source, now) {
                        return KeyEffect::None;
                    }
                    self.last_toggle.insert(action, (source, now));
                    KeyEffect::SetPtt(!current_ptt_active)
                }
            },
        }
    }

    /// Handles a key release from `source`.
    pub fn release(
        &mut self,
        action: KeyAction,
        source: KeySource,
        input_mode: StoredInputMode,
        in_call: bool,
        current_ptt_active: bool,
    ) -> KeyEffect {
        if action != KeyAction::Talk || input_mode != StoredInputMode::PushToTalk {
            return KeyEffect::None;
        }
        match source {
            KeySource::Global => self.ptt_held_global = false,
            KeySource::FocusedWindow => self.ptt_held_focused = false,
        }
        let desired = in_call && (self.ptt_held_global || self.ptt_held_focused);
        if desired != current_ptt_active {
            KeyEffect::SetPtt(desired)
        } else {
            KeyEffect::None
        }
    }

    /// Releases a talk key held only by the focused window when the window loses focus.
    pub fn on_window_blur(
        &mut self,
        input_mode: StoredInputMode,
        in_call: bool,
        current_ptt_active: bool,
    ) -> KeyEffect {
        if !self.ptt_held_focused {
            return KeyEffect::None;
        }
        self.ptt_held_focused = false;
        if input_mode != StoredInputMode::PushToTalk {
            return KeyEffect::None;
        }
        let desired = in_call && self.ptt_held_global;
        if desired != current_ptt_active {
            KeyEffect::SetPtt(desired)
        } else {
            KeyEffect::None
        }
    }

    /// Clears all held state (when input mode changes, talk key changes, or a call ends).
    pub fn reset_ptt(&mut self) {
        self.ptt_held_global = false;
        self.ptt_held_focused = false;
    }

    fn is_duplicate_toggle(&self, action: KeyAction, source: KeySource, now: Instant) -> bool {
        self.last_toggle
            .get(&action)
            .is_some_and(|&(prev_source, prev_at)| {
                prev_source != source && now.saturating_duration_since(prev_at) < KEY_DEDUP_WINDOW
            })
    }
}
