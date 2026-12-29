//! Going Away after a while without the user, and coming back. Only the changes made here, in this
//! run of the program or the one before it, are its own to undo: it waits for the server's word
//! before restoring Online, and never touches a status chosen by hand.

use pylon_call_api::{GeneralSettings, Presence};
use pylon_chat_api::PresenceKind;

pub const DEFAULT_IDLE_MINUTES: u32 = 15;
pub const MIN_IDLE_MINUTES: u32 = 1;
pub const MAX_IDLE_MINUTES: u32 = 1440;
/// How often the system's idle time is read.
pub const IDLE_POLL_INTERVAL_MS: u64 = 5_000;
/// A change the server has not answered is not sent again sooner than this.
pub const PRESENCE_RETRY_MS: u64 = 15_000;

/// Whether `minutes` is a whole number the setting takes.
pub fn valid_idle_minutes(minutes: f64) -> bool {
    minutes.fract() == 0.0
        && minutes >= f64::from(MIN_IDLE_MINUTES)
        && minutes <= f64::from(MAX_IDLE_MINUTES)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleSettings {
    pub enabled: bool,
    pub minutes: u32,
}

impl Default for IdleSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            minutes: DEFAULT_IDLE_MINUTES,
        }
    }
}

impl IdleSettings {
    /// On unless it says off; 15 minutes unless it names a number the setting takes.
    pub fn normalized(enabled: Option<bool>, minutes: Option<f64>) -> Self {
        Self {
            enabled: enabled != Some(false),
            minutes: minutes
                .filter(|&m| valid_idle_minutes(m))
                .map_or(DEFAULT_IDLE_MINUTES, |m| m as u32),
        }
    }
}

impl From<&GeneralSettings> for IdleSettings {
    fn from(settings: &GeneralSettings) -> Self {
        Self::normalized(
            Some(settings.auto_idle_enabled),
            Some(f64::from(settings.auto_idle_minutes)),
        )
    }
}

/// The idle time with talking counted as activity: somebody in a call can go many minutes without
/// touching the mouse or keyboard. It is the shorter of the system's idle time and the time since
/// we last spoke, and 0 while speaking. A reading that is no time at all is passed through, so
/// that it is ignored.
pub fn idle_seconds_with_voice(
    system_seconds: f64,
    speaking: bool,
    last_spoke_ms: Option<u64>,
    now_ms: u64,
) -> f64 {
    if !system_seconds.is_finite() || system_seconds < 0.0 {
        return system_seconds;
    }
    if speaking {
        return 0.0;
    }
    last_spoke_ms.map_or(system_seconds, |spoke| {
        system_seconds.min(now_ms.saturating_sub(spoke) as f64 / 1000.0)
    })
}

/// When we last spoke where others could hear: talking with the microphone neither muted nor
/// deafened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VoiceActivity {
    speaking: bool,
    last_spoke_ms: Option<u64>,
}

impl VoiceActivity {
    /// Stamps the start and the end of each burst of speech.
    pub fn set(&mut self, speaking: bool, now_ms: u64) {
        if speaking != self.speaking {
            self.speaking = speaking;
            self.last_spoke_ms = Some(now_ms);
        }
    }

    pub fn idle_seconds(&self, system_seconds: f64, now_ms: u64) -> f64 {
        idle_seconds_with_voice(system_seconds, self.speaking, self.last_spoke_ms, now_ms)
    }

    /// The account changed.
    pub fn reset(&mut self) {
        self.last_spoke_ms = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pending {
    from: Option<Presence>,
    to: Presence,
    sent_at_ms: u64,
}

/// One reading.
#[derive(Debug, Clone, Copy)]
pub struct IdleTick {
    /// Our status as the server has it; `None` when it has not said.
    pub status: Option<Presence>,
    /// Without the user for this long, voice counted.
    pub idle_seconds: f64,
    pub settings: IdleSettings,
    pub now_ms: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutoIdle {
    auto_away: bool,
    pending: Option<Pending>,
    manual: bool,
}

impl AutoIdle {
    /// Signed out, or another account or server.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether the Away we have, or have asked for, is of our own making.
    pub fn away_is_ours(&self) -> bool {
        self.auto_away || self.pending.is_some_and(|p| p.to == Presence::Away)
    }

    /// The Away we have was made here before the program ended.
    pub fn take_up_away(&mut self) {
        self.auto_away = true;
    }

    /// The user chose a status: it is left alone until they have been active again.
    pub fn manual_status_selected(&mut self) {
        self.reset();
        self.manual = true;
    }

    /// Looks at a reading and asks `send` for a change of status where one is due. `send` says
    /// whether it went out; one that did not is not taken as ours.
    pub fn tick(&mut self, at: &IdleTick, send: impl FnOnce(PresenceKind) -> bool) {
        if !at.idle_seconds.is_finite() || at.idle_seconds < 0.0 {
            return;
        }
        let idle = at.settings.enabled
            && at.idle_seconds >= f64::from(at.settings.minutes.saturating_mul(60));
        if !idle {
            self.manual = false;
        }

        if let Some(pending) = self.pending {
            if at.status == Some(pending.to) {
                self.auto_away = pending.to == Presence::Away;
                self.pending = None;
            } else if at.status != pending.from {
                // Another device chose a different status while ours was on its way.
                self.reset();
            } else {
                let still_wanted = if pending.to == Presence::Away {
                    idle
                } else {
                    !idle
                };
                // Activity that changed while the answer is awaited keeps the change ours,
                // without sending a choice that no longer holds.
                if at.now_ms.saturating_sub(pending.sent_at_ms) < PRESENCE_RETRY_MS || !still_wanted
                {
                    return;
                }
                self.pending = None;
            }
        }
        if self.auto_away && at.status.is_some_and(|status| status != Presence::Away) {
            self.auto_away = false;
            // Another device took over. Its choice of Online is not fought every few seconds
            // while this computer stays unattended.
            self.manual = idle;
        }

        let (next, kind) = if self.auto_away && !idle {
            (Presence::Online, PresenceKind::Online)
        } else if !self.manual && idle && at.status == Some(Presence::Online) {
            (Presence::Away, PresenceKind::Away)
        } else {
            return;
        };
        if send(kind) {
            self.pending = Some(Pending {
                from: at.status,
                to: next,
                sent_at_ms: at.now_ms,
            });
        }
    }
}
