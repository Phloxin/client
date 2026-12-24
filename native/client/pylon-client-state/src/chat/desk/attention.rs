//! What the program's icon shows while it waits for the user: the number of conversations waiting,
//! and a flashing taskbar button. The host puts them there.

use std::collections::BTreeSet;

use super::notify::KEY_MAX;

/// The most the badge shows.
pub const BADGE_MAX: u32 = 9999;
/// A drawn badge writes a larger number than this as "9+".
pub const BADGE_PLUS_ABOVE: u32 = 9;

/// A count as a drawn badge writes it.
pub fn badge_label(count: u32) -> String {
    if count > BADGE_PLUS_ABOVE {
        format!("{BADGE_PLUS_ABOVE}+")
    } else {
        count.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionEffect {
    /// Show this number; 0 takes the badge away.
    Badge(u32),
    Flash(bool),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attention {
    shown: Option<u32>,
    /// The notification keys the button flashes for.
    flashing: BTreeSet<String>,
    window_gone: bool,
}

impl Attention {
    pub fn count(&self) -> u32 {
        self.shown.unwrap_or(0)
    }

    pub fn flashing(&self) -> impl Iterator<Item = &str> {
        self.flashing.iter().map(String::as_str)
    }

    fn effect(&self, effect: AttentionEffect) -> Option<AttentionEffect> {
        (!self.window_gone).then_some(effect)
    }

    /// The window is closed: nothing more is asked of it.
    pub fn window_gone(&mut self) {
        self.window_gone = true;
    }

    /// Takes the number of conversations waiting and the badge's setting. It counts on under Do
    /// Not Disturb, which only silences interruptions.
    pub fn set_waiting(&mut self, waiting: usize, badge_on: bool) -> Option<AttentionEffect> {
        let count = if badge_on {
            u32::try_from(waiting).unwrap_or(BADGE_MAX).min(BADGE_MAX)
        } else {
            0
        };
        if self.shown == Some(count) {
            return None;
        }
        self.shown = Some(count);
        self.effect(AttentionEffect::Badge(count))
    }

    /// Flashes the button for `key` until the window gains the focus or every key it flashes for
    /// is settled. Nothing while the window has the focus.
    pub fn flash(&mut self, key: &str, focused: bool) -> Option<AttentionEffect> {
        if key.is_empty() || key.encode_utf16().count() > KEY_MAX || focused {
            return None;
        }
        self.flashing.insert(key.to_owned());
        self.effect(AttentionEffect::Flash(true))
    }

    /// What `key` flashed for is over: the ring ended, or its chat was read.
    pub fn settle(&mut self, key: &str) -> Option<AttentionEffect> {
        if self.flashing.remove(key) && self.flashing.is_empty() {
            self.effect(AttentionEffect::Flash(false))
        } else {
            None
        }
    }

    /// The window gained the focus.
    pub fn settle_all(&mut self) -> Option<AttentionEffect> {
        if self.flashing.is_empty() {
            return None;
        }
        self.flashing.clear();
        self.effect(AttentionEffect::Flash(false))
    }
}
