// Pure key-combination matching and cross-source deduplication.

use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};

use pylon_call_api::{KeyAction, KeyCombo, KeyEvent, KeyName, KeySettings, StoredInputMode};

/// Canonical evaluation order when assigning keys and resolving duplicates.
pub const ACTIONS: [KeyAction; 3] = [KeyAction::Mute, KeyAction::Deafen, KeyAction::Talk];

/// Window within which a flip press reported by both global and focused sources counts once.
pub const CROSS_SOURCE_DEDUP_WINDOW: Duration = Duration::from_millis(500);

/// Active modifier state at the moment a key event occurs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub alt_gr: bool,
    pub shift: bool,
    pub meta: bool,
}

impl Modifiers {
    pub fn from_combo(combo: &KeyCombo) -> Self {
        Self {
            ctrl: combo.ctrl,
            alt: combo.alt,
            alt_gr: combo.alt_gr,
            shift: combo.shift,
            meta: combo.meta,
        }
    }

    pub fn is_empty(self) -> bool {
        !self.ctrl && !self.alt && !self.alt_gr && !self.shift && !self.meta
    }
}

/// Resolution of one action slot after checking unassigned state, input mode, and duplicates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotAssignment {
    Unassigned,
    Duplicate(KeyAction),
    Bound(KeyCombo),
}

/// Resolves all three action slots in priority order (`Mute`, `Deafen`, `Talk`).
///
/// `Talk` is only armed when `input_mode` is `PushToTalk` or `ToggleToTalk`.
/// A later action with the same combination as an earlier armed action resolves to `Duplicate`.
pub fn resolve_assignments(
    keys: &KeySettings,
    input_mode: StoredInputMode,
) -> [(KeyAction, SlotAssignment); 3] {
    let raw = [
        (KeyAction::Mute, keys.mute.as_ref()),
        (KeyAction::Deafen, keys.deafen.as_ref()),
        (
            KeyAction::Talk,
            if input_mode == StoredInputMode::VoiceActivity {
                None
            } else {
                keys.talk.as_ref()
            },
        ),
    ];

    let mut claimed: Vec<(KeyAction, &KeyCombo)> = Vec::with_capacity(3);
    let mut out = Vec::with_capacity(3);

    for (action, maybe_combo) in raw {
        let slot = match maybe_combo {
            None => SlotAssignment::Unassigned,
            Some(combo) => {
                if let Some((owner, _)) = claimed.iter().find(|(_, c)| *c == combo) {
                    SlotAssignment::Duplicate(*owner)
                } else {
                    claimed.push((action, combo));
                    SlotAssignment::Bound(combo.clone())
                }
            }
        };
        out.push((action, slot));
    }

    out.try_into().expect("three actions")
}

/// Outcome of updating a [`ComboMatcher`]'s bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatcherSetResult {
    pub assignments: [(KeyAction, SlotAssignment); 3],
    pub released: Vec<KeyEvent>,
}

/// Pure stateful key-combination matcher shared by Windows raw input and focused-window input.
///
/// Rules:
/// - A press requires the main key going down with the exact modifiers of the bound combination.
/// - Standalone `Ctrl` and `Alt` match when no other modifier is held (regardless of whether the
///   caller already set the key's own modifier flag in `Modifiers`).
/// - Repeats (either flagged via `is_repeat` or repeated downs while already held) are dropped.
/// - Keys already held when started (registered via [`Self::mark_held_at_start`]) are ignored
///   until released.
/// - A release happens when the main key goes up, regardless of modifier state.
#[derive(Debug, Default)]
pub struct ComboMatcher {
    bindings: BTreeMap<KeyAction, KeyCombo>,
    active: BTreeMap<KeyAction, KeyName>,
    pressed_keys: HashSet<KeyName>,
    held_at_start: HashSet<KeyName>,
}

impl ComboMatcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks a key that was already physically down at startup so it will not trigger until after
    /// a release.
    pub fn mark_held_at_start(&mut self, key: KeyName) {
        self.held_at_start.insert(key);
    }

    /// Updates bound combinations and input mode. Releases any currently active action whose
    /// binding changed, became unassigned, or became a duplicate.
    pub fn set(&mut self, keys: &KeySettings, input_mode: StoredInputMode) -> MatcherSetResult {
        let assignments = resolve_assignments(keys, input_mode);
        let mut new_bindings = BTreeMap::new();
        for (action, slot) in &assignments {
            if let SlotAssignment::Bound(combo) = slot {
                new_bindings.insert(*action, combo.clone());
            }
        }

        let mut released = Vec::new();
        let active_actions: Vec<KeyAction> = self.active.keys().copied().collect();
        for action in active_actions {
            if self.bindings.get(&action) != new_bindings.get(&action) {
                self.active.remove(&action);
                released.push(KeyEvent::Released(action));
            }
        }

        self.bindings = new_bindings;
        MatcherSetResult {
            assignments,
            released,
        }
    }

    /// Processes a key or mouse-button press.
    pub fn key_down(
        &mut self,
        key: KeyName,
        modifiers: Modifiers,
        is_repeat: bool,
    ) -> Vec<KeyEvent> {
        if is_repeat || self.held_at_start.contains(&key) {
            return Vec::new();
        }
        if !self.pressed_keys.insert(key.clone()) {
            return Vec::new();
        }

        let mut events = Vec::new();
        for (&action, combo) in &self.bindings {
            if combo.key != key || self.active.contains_key(&action) {
                continue;
            }
            if combo_matches(combo, modifiers) {
                self.active.insert(action, key.clone());
                events.push(KeyEvent::Pressed(action));
            }
        }
        events
    }

    /// Processes a key or mouse-button release. Releases any active action triggered by `key`
    /// regardless of modifier state.
    pub fn key_up(&mut self, key: &KeyName) -> Vec<KeyEvent> {
        self.pressed_keys.remove(key);
        if self.held_at_start.remove(key) {
            return Vec::new();
        }

        let mut released_actions = Vec::new();
        for (&action, trigger_key) in &self.active {
            if trigger_key == key {
                released_actions.push(action);
            }
        }

        let mut events = Vec::with_capacity(released_actions.len());
        for action in released_actions {
            self.active.remove(&action);
            events.push(KeyEvent::Released(action));
        }
        events
    }

    /// Explicitly releases one active action (for example when polling detects a missed key-up).
    pub fn release_action(&mut self, action: KeyAction) -> Option<KeyEvent> {
        let key = self.active.remove(&action)?;
        self.pressed_keys.remove(&key);
        Some(KeyEvent::Released(action))
    }

    /// Releases every active action and clears held key tracking (on focus loss, session lock,
    /// or system suspend).
    pub fn release_all(&mut self) -> Vec<KeyEvent> {
        self.pressed_keys.clear();
        self.held_at_start.clear();
        let active_actions: Vec<KeyAction> = self.active.keys().copied().collect();
        self.active.clear();
        active_actions.into_iter().map(KeyEvent::Released).collect()
    }

    pub fn is_active(&self, action: KeyAction) -> bool {
        self.active.contains_key(&action)
    }

    pub fn bound_combo(&self, action: KeyAction) -> Option<&KeyCombo> {
        self.bindings.get(&action)
    }

    pub fn is_key_pressed(&self, key: &KeyName) -> bool {
        self.pressed_keys.contains(key)
    }
}

fn combo_matches(combo: &KeyCombo, modifiers: Modifiers) -> bool {
    if combo.key.is_standalone_modifier() {
        match combo.key.as_str() {
            "Ctrl" => !modifiers.alt && !modifiers.alt_gr && !modifiers.shift && !modifiers.meta,
            "Alt" => !modifiers.ctrl && !modifiers.alt_gr && !modifiers.shift && !modifiers.meta,
            _ => false,
        }
    } else {
        modifiers == Modifiers::from_combo(combo)
    }
}

/// Origin of a key event when merging global and focused-window input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Global,
    Focused,
}

/// Merges events from global keys and focused-window keys so that:
/// - Flip actions (`Mute`, `Deafen`, and `Talk` in `ToggleToTalk`) reported by both sources within
///   500 ms count once.
/// - Push-to-talk (`Talk` in `PushToTalk`) stays held as long as either source holds it, and
///   losing window focus only releases it when the focused window was the sole holder.
#[derive(Debug)]
pub struct KeySourceMerger {
    input_mode: StoredInputMode,
    last_flip: BTreeMap<KeyAction, (KeySource, Instant)>,
    ptt_global: bool,
    ptt_focused: bool,
}

impl Default for KeySourceMerger {
    fn default() -> Self {
        Self::new()
    }
}

impl KeySourceMerger {
    pub fn new() -> Self {
        Self {
            input_mode: StoredInputMode::VoiceActivity,
            last_flip: BTreeMap::new(),
            ptt_global: false,
            ptt_focused: false,
        }
    }

    /// Updates the active input mode, releasing push-to-talk if it was held and the mode changed.
    pub fn set_input_mode(&mut self, input_mode: StoredInputMode) -> Vec<KeyEvent> {
        if self.input_mode == input_mode {
            return Vec::new();
        }
        let was_ptt_held =
            self.input_mode == StoredInputMode::PushToTalk && (self.ptt_global || self.ptt_focused);
        self.input_mode = input_mode;
        self.ptt_global = false;
        self.ptt_focused = false;
        self.last_flip.remove(&KeyAction::Talk);
        if was_ptt_held {
            vec![KeyEvent::Released(KeyAction::Talk)]
        } else {
            Vec::new()
        }
    }

    /// Feeds one event from `source` at timestamp `now` and returns the merged events to forward.
    pub fn on_event(&mut self, source: KeySource, event: KeyEvent, now: Instant) -> Vec<KeyEvent> {
        match event {
            KeyEvent::Pressed(KeyAction::Talk)
                if self.input_mode == StoredInputMode::PushToTalk =>
            {
                let was_held = self.ptt_global || self.ptt_focused;
                match source {
                    KeySource::Global => self.ptt_global = true,
                    KeySource::Focused => self.ptt_focused = true,
                }
                if !was_held {
                    vec![KeyEvent::Pressed(KeyAction::Talk)]
                } else {
                    Vec::new()
                }
            }
            KeyEvent::Released(KeyAction::Talk)
                if self.input_mode == StoredInputMode::PushToTalk =>
            {
                let was_held = self.ptt_global || self.ptt_focused;
                match source {
                    KeySource::Global => self.ptt_global = false,
                    KeySource::Focused => self.ptt_focused = false,
                }
                if was_held && !self.ptt_global && !self.ptt_focused {
                    vec![KeyEvent::Released(KeyAction::Talk)]
                } else {
                    Vec::new()
                }
            }
            KeyEvent::Pressed(action) => {
                if action == KeyAction::Talk && self.input_mode == StoredInputMode::VoiceActivity {
                    return Vec::new();
                }
                if let Some(&(prev_source, prev_time)) = self.last_flip.get(&action)
                    && prev_source != source
                    && now.saturating_duration_since(prev_time) < CROSS_SOURCE_DEDUP_WINDOW
                {
                    return Vec::new();
                }
                self.last_flip.insert(action, (source, now));
                vec![KeyEvent::Pressed(action)]
            }
            KeyEvent::Released(action) => {
                // Flip actions act on press; still allow release through if not PTT.
                vec![KeyEvent::Released(action)]
            }
            other => vec![other],
        }
    }

    /// Releases push-to-talk if it was held only by the focused window.
    pub fn on_focus_lost(&mut self) -> Vec<KeyEvent> {
        if self.input_mode != StoredInputMode::PushToTalk {
            self.ptt_focused = false;
            return Vec::new();
        }
        let was_held = self.ptt_global || self.ptt_focused;
        self.ptt_focused = false;
        if was_held && !self.ptt_global {
            vec![KeyEvent::Released(KeyAction::Talk)]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn combo(s: &str) -> KeyCombo {
        KeyCombo::parse(s).unwrap_or_else(|| panic!("invalid combo {s}"))
    }

    fn key(s: &str) -> KeyName {
        KeyName::parse(s).unwrap_or_else(|| panic!("invalid key {s}"))
    }

    #[test]
    fn exact_modifier_match_and_release_regardless_of_modifiers() {
        let mut m = ComboMatcher::new();
        let keys = KeySettings {
            mute: Some(combo("Ctrl+Shift+M")),
            deafen: None,
            talk: Some(combo("F9")),
        };
        m.set(&keys, StoredInputMode::PushToTalk);

        // Missing Shift -> no match.
        assert!(
            m.key_down(
                key("M"),
                Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
                false
            )
            .is_empty()
        );
        // Release M so it's no longer in pressed_keys.
        assert!(m.key_up(&key("M")).is_empty());

        // Extra Alt -> no match.
        assert!(
            m.key_down(
                key("M"),
                Modifiers {
                    ctrl: true,
                    shift: true,
                    alt: true,
                    ..Default::default()
                },
                false
            )
            .is_empty()
        );
        assert!(m.key_up(&key("M")).is_empty());

        // Exact Ctrl+Shift -> matches Mute.
        assert_eq!(
            m.key_down(
                key("M"),
                Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                false
            ),
            vec![KeyEvent::Pressed(KeyAction::Mute)]
        );

        // Release M even after modifiers were released -> still releases Mute.
        assert_eq!(
            m.key_up(&key("M")),
            vec![KeyEvent::Released(KeyAction::Mute)]
        );
    }

    #[test]
    fn repeats_are_dropped_with_or_without_flag() {
        let mut m = ComboMatcher::new();
        let keys = KeySettings {
            mute: None,
            deafen: None,
            talk: Some(combo("V")),
        };
        m.set(&keys, StoredInputMode::PushToTalk);

        assert_eq!(
            m.key_down(key("V"), Modifiers::default(), false),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        // Flagged repeat.
        assert!(m.key_down(key("V"), Modifiers::default(), true).is_empty());
        // Unflagged repeat while still held.
        assert!(m.key_down(key("V"), Modifiers::default(), false).is_empty());
        // Release.
        assert_eq!(
            m.key_up(&key("V")),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );
        // Duplicate key_up does nothing.
        assert!(m.key_up(&key("V")).is_empty());
    }

    #[test]
    fn standalone_ctrl_and_alt_match_only_without_other_modifiers() {
        let mut m = ComboMatcher::new();
        let keys = KeySettings {
            mute: Some(combo("Alt")),
            deafen: None,
            talk: Some(combo("Ctrl")),
        };
        m.set(&keys, StoredInputMode::PushToTalk);

        // Ctrl with Shift held does not match standalone Ctrl.
        assert!(
            m.key_down(
                key("Ctrl"),
                Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                false
            )
            .is_empty()
        );
        assert!(m.key_up(&key("Ctrl")).is_empty());

        // Ctrl with only ctrl flag set (or empty modifiers) matches standalone Ctrl.
        assert_eq!(
            m.key_down(
                key("Ctrl"),
                Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
                false
            ),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert_eq!(
            m.key_up(&key("Ctrl")),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );

        // Alt with AltGr active does not match standalone Alt.
        assert!(
            m.key_down(
                key("Alt"),
                Modifiers {
                    alt_gr: true,
                    ..Default::default()
                },
                false
            )
            .is_empty()
        );
        assert!(m.key_up(&key("Alt")).is_empty());

        // Standalone Alt with no other modifiers matches Mute.
        assert_eq!(
            m.key_down(key("Alt"), Modifiers::default(), false),
            vec![KeyEvent::Pressed(KeyAction::Mute)]
        );
        assert_eq!(
            m.key_up(&key("Alt")),
            vec![KeyEvent::Released(KeyAction::Mute)]
        );
    }

    #[test]
    fn mouse_side_buttons_work_alone_and_with_modifiers() {
        let mut m = ComboMatcher::new();
        let keys = KeySettings {
            mute: Some(combo("Ctrl+XButton1")),
            deafen: None,
            talk: Some(combo("XButton2")),
        };
        m.set(&keys, StoredInputMode::PushToTalk);

        assert_eq!(
            m.key_down(key("XButton2"), Modifiers::default(), false),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert_eq!(
            m.key_up(&key("XButton2")),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );

        assert!(
            m.key_down(key("XButton1"), Modifiers::default(), false)
                .is_empty()
        );
        assert!(m.key_up(&key("XButton1")).is_empty());

        assert_eq!(
            m.key_down(
                key("XButton1"),
                Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
                false
            ),
            vec![KeyEvent::Pressed(KeyAction::Mute)]
        );
        assert_eq!(
            m.key_up(&key("XButton1")),
            vec![KeyEvent::Released(KeyAction::Mute)]
        );
    }

    #[test]
    fn duplicate_detection_preserves_earlier_action_and_disarms_talk_in_voice_activity() {
        let keys = KeySettings {
            mute: Some(combo("Ctrl+M")),
            deafen: Some(combo("Ctrl+M")),
            talk: Some(combo("Ctrl+M")),
        };
        let res = resolve_assignments(&keys, StoredInputMode::PushToTalk);
        assert_eq!(
            res,
            [
                (KeyAction::Mute, SlotAssignment::Bound(combo("Ctrl+M"))),
                (
                    KeyAction::Deafen,
                    SlotAssignment::Duplicate(KeyAction::Mute)
                ),
                (KeyAction::Talk, SlotAssignment::Duplicate(KeyAction::Mute)),
            ]
        );

        // In VoiceActivity, Talk is unassigned rather than duplicate.
        let res_va = resolve_assignments(&keys, StoredInputMode::VoiceActivity);
        assert_eq!(res_va[2], (KeyAction::Talk, SlotAssignment::Unassigned));
    }

    #[test]
    fn key_held_at_start_is_ignored_until_released() {
        let mut m = ComboMatcher::new();
        m.mark_held_at_start(key("F9"));
        m.set(
            &KeySettings {
                mute: None,
                deafen: None,
                talk: Some(combo("F9")),
            },
            StoredInputMode::PushToTalk,
        );

        // Repeats while held from start produce nothing.
        assert!(
            m.key_down(key("F9"), Modifiers::default(), false)
                .is_empty()
        );
        assert!(m.key_down(key("F9"), Modifiers::default(), true).is_empty());
        // Initial release produces no Released event.
        assert!(m.key_up(&key("F9")).is_empty());

        // Subsequent press and release work normally.
        assert_eq!(
            m.key_down(key("F9"), Modifiers::default(), false),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert_eq!(
            m.key_up(&key("F9")),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );
    }

    #[test]
    fn rebinding_or_disarming_while_held_releases_active_action() {
        let mut m = ComboMatcher::new();
        let keys = KeySettings {
            mute: None,
            deafen: None,
            talk: Some(combo("F9")),
        };
        m.set(&keys, StoredInputMode::PushToTalk);
        assert_eq!(
            m.key_down(key("F9"), Modifiers::default(), false),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );

        let update = m.set(&keys, StoredInputMode::VoiceActivity);
        assert_eq!(update.released, vec![KeyEvent::Released(KeyAction::Talk)]);
        assert!(!m.is_active(KeyAction::Talk));
    }

    #[test]
    fn cross_source_merger_deduplicates_flips_and_refcounts_ptt() {
        let mut merger = KeySourceMerger::new();
        let t0 = Instant::now();

        // Flip action from both sources within 500 ms counts once.
        assert_eq!(
            merger.on_event(KeySource::Focused, KeyEvent::Pressed(KeyAction::Mute), t0),
            vec![KeyEvent::Pressed(KeyAction::Mute)]
        );
        assert!(
            merger
                .on_event(
                    KeySource::Global,
                    KeyEvent::Pressed(KeyAction::Mute),
                    t0 + Duration::from_millis(100)
                )
                .is_empty()
        );
        // After 500 ms, another press counts.
        assert_eq!(
            merger.on_event(
                KeySource::Global,
                KeyEvent::Pressed(KeyAction::Mute),
                t0 + Duration::from_millis(500)
            ),
            vec![KeyEvent::Pressed(KeyAction::Mute)]
        );

        // Toggle-to-talk also deduplicates within 500 ms.
        merger.set_input_mode(StoredInputMode::ToggleToTalk);
        assert_eq!(
            merger.on_event(KeySource::Global, KeyEvent::Pressed(KeyAction::Talk), t0),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert!(
            merger
                .on_event(
                    KeySource::Focused,
                    KeyEvent::Pressed(KeyAction::Talk),
                    t0 + Duration::from_millis(50)
                )
                .is_empty()
        );

        // Push-to-talk stays held if either source holds it.
        merger.set_input_mode(StoredInputMode::PushToTalk);
        assert_eq!(
            merger.on_event(KeySource::Focused, KeyEvent::Pressed(KeyAction::Talk), t0),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert!(
            merger
                .on_event(KeySource::Global, KeyEvent::Pressed(KeyAction::Talk), t0)
                .is_empty()
        );
        // Losing focus does not release PTT because Global still holds it.
        assert!(merger.on_focus_lost().is_empty());
        assert_eq!(
            merger.on_event(KeySource::Global, KeyEvent::Released(KeyAction::Talk), t0),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );

        // When held only by Focused, losing focus releases PTT.
        assert_eq!(
            merger.on_event(KeySource::Focused, KeyEvent::Pressed(KeyAction::Talk), t0),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert_eq!(
            merger.on_focus_lost(),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );
    }
}
