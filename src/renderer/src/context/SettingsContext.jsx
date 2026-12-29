import { createContext, useContext, useState, useEffect } from 'react'
import {
  setOutputDevice,
  setMasterVolume,
  setStreamAttenuation,
  setNativeInputDevice,
  setNativeOutputDevice
} from '../lib/soup'
import {
  setSoundStateMap,
  setToastStateMap,
  setSoundOutputDevice,
  setActiveSoundpack,
  setSoundVolume
} from '../lib/sounds'
import { setBadgeEnabled } from '../lib/attention'
import { setOsNotifyPrefs } from '../lib/osNotifications'
import { applyAppearanceSettings, applyAnimationSettings, UI_FONTS } from '../lib/uiSettings'
import { prefersReducedMotion } from '../lib/animation'
import { normalizeAutoIdleSettings } from '../lib/autoIdle'
import { DEFAULT_APP_SHORTCUTS } from '../lib/useAppShortcuts'

const SettingsContext = createContext(null)

// Audio encoding constants — not exposed in settings UI
const AUDIO_SAMPLE_RATE = 48000
const AUDIO_CHANNEL_COUNT = 1
const AUDIO_BITRATE = 128000
const MIC_SETTINGS_VERSION = 3

const DEFAULT_SETTINGS = {
  echoCancellation: false,
  // Mutually exclusive with useRnnoise - AI suppression is the default, so the
  // basic browser suppressor starts off (see AudioSettings for the toggle logic).
  noiseSuppression: false,
  autoGainControl: false,
  sampleRate: AUDIO_SAMPLE_RATE,
  channelCount: AUDIO_CHANNEL_COUNT,
  bitrate: AUDIO_BITRATE,
  deviceId: 'default',
  useVolumeGate: false,
  // On the shared speech-band RMS scale (see createSpeechLevelReader in soup.js).
  volumeGateThreshold: 15,
  useRnnoise: true,
  // Off by default: publishes stereo 128 kbps Opus in music mode with the
  // browser's speech DSP disabled (see micAudioProfile.js). Costs bandwidth and
  // gives up echo cancellation / noise suppression, so it stays opt-in.
  hifiVoice: false,
  outputDeviceId: 'default',
  outputVolume: 100,
  // The devices native voice uses (lib/soup/nativeVoice.js), apart from deviceId and
  // outputDeviceId above, which are Chromium's own ids and mean nothing to the voice process:
  // the OS's device ids ('default' follows the OS's default), each with the device's name
  // (nativeInputDeviceName, nativeOutputDeviceName, absent for the default) so that a device
  // that is not there can still be named. A choice made for one path is not carried to the other.
  nativeInputDeviceId: 'default',
  nativeOutputDeviceId: 'default',
  // Stream attenuation lowers watched streams' audio while someone talks. Off
  // until the user switches it on, so nothing changes on update. The amount is
  // the percent to lower by, 50 (-12 dB) so that switching it on does something
  // at once. The two switches pick whose talking counts: other people's, and
  // our own.
  streamAttenuationEnabled: false,
  streamAttenuation: 50,
  streamAttenuationOthers: true,
  streamAttenuationSelf: false,
  // Bumped when a change makes an existing stored value mean something different;
  // read by migrateMicSettings to rewrite old saves.
  settingsVersion: MIC_SETTINGS_VERSION
}

const DEFAULT_APPEARANCE = {
  transparencyEnabled: false,
  transparencyOpacity: 85,
  gradientsEnabled: true,
  shadowsEnabled: true,
  fontFamily: 'inter',
  clientPanelPosition: 'left',
  // 'cozy' = avatar + name + time + message (default); 'compact' = name + time + message, no avatar.
  messageDisplay: 'cozy',
  // Server-group decorations on client rows (tag pills / icon badges).
  showGroupTags: true,
  showGroupIcons: true
}

// No shortcuts assigned by default; a value is a combo string like "Ctrl+Shift+M".
const DEFAULT_KEYBINDS = {
  toggleMicMute: null,
  toggleSoundMute: null
}

const DEFAULT_ANIMATIONS = {
  // enabled is the master switch; the rest are 'off' or a per-category style.
  enabled: true,
  channelSwitch: 'fade', // 'fade' | 'off'
  userJoin: 'pop', // 'pop' | 'off'
  channelList: 'pop', // 'pop' | 'off'
  overlays: 'on', // modals, menus, toasts — 'on' | 'off'
  messages: 'slide', // new chat messages — 'slide' | 'off'
  streamFocus: 'on', // stream tiles moving into/out of focus — 'on' | 'off'
  tabs: 'on', // tabs sliding aside for a dragged tab, drop zones — 'on' | 'off'
  callBar: 'on' // the DM call bar and a tab's call symbol — 'on' | 'off'
}

// 'slide' was retired for user-join / channel-list (only 'pop' read well there)
// and later for channel-switch too (fade is the only non-off style now); fold any
// persisted 'slide' back to that category's remaining style so old saves don't
// dangle on a value the UI no longer offers.
function migrateAnimations(settings) {
  const next = { ...settings }
  if (next.userJoin === 'slide') next.userJoin = 'pop'
  if (next.channelList === 'slide') next.channelList = 'pop'
  if (next.channelSwitch === 'slide') next.channelSwitch = 'fade'
  return next
}

// Fonts have been retired from the picker (Open Sans, DM Sans, …). A saved id
// that's no longer offered leaves the Settings dropdown showing nothing while
// applyAppearanceSettings quietly renders the default — fold it back on load so
// the two agree.
function migrateAppearance(settings) {
  if (UI_FONTS.some((f) => f.id === settings.fontFamily)) return settings
  return { ...settings, fontFamily: DEFAULT_APPEARANCE.fontFamily }
}

// Reset thresholds saved against an older meter scale. Version 2 introduced the
// shared speech-band RMS metric; version 3 gives speech more usable headroom by
// moving its dBFS range, so an old numeric threshold is no longer comparable.
function migrateMicSettings(saved) {
  const merged = { ...DEFAULT_SETTINGS, ...saved }
  if ((Number(saved.settingsVersion) || 0) < MIC_SETTINGS_VERSION) {
    merged.volumeGateThreshold = DEFAULT_SETTINGS.volumeGateThreshold
    merged.settingsVersion = DEFAULT_SETTINGS.settingsVersion
  }
  return merged
}

// The JSON saved under `key`, passed through `revive`; `fallback` when nothing is saved or it
// can't be read.
function loadSaved(key, fallback, revive = (saved) => saved) {
  try {
    const saved = localStorage.getItem(key)
    return saved ? revive(JSON.parse(saved)) : fallback
  } catch {
    return fallback
  }
}

// A state updater that merges `changes` over the previous object and saves the result under `key`.
const mergeAndSave = (key, changes) => (prev) => {
  const merged = { ...prev, ...changes }
  localStorage.setItem(key, JSON.stringify(merged))
  return merged
}

export function SettingsProvider({ children }) {
  const [autoIdleSettings, setAutoIdleSettings] = useState(() => {
    try {
      return normalizeAutoIdleSettings(JSON.parse(localStorage.getItem('autoIdleSettings')))
    } catch {
      return normalizeAutoIdleSettings()
    }
  })

  const updateAutoIdleSettings = (changes) => {
    setAutoIdleSettings((prev) => normalizeAutoIdleSettings({ ...prev, ...changes }))
  }

  useEffect(() => {
    try {
      localStorage.setItem('autoIdleSettings', JSON.stringify(autoIdleSettings))
    } catch (err) {
      console.warn('Could not save auto idle settings:', err)
    }
  }, [autoIdleSettings])

  const [appearanceSettings, setAppearanceSettings] = useState(() =>
    loadSaved('appearanceSettings', DEFAULT_APPEARANCE, (saved) =>
      migrateAppearance({ ...DEFAULT_APPEARANCE, ...saved })
    )
  )

  useEffect(() => {
    applyAppearanceSettings(appearanceSettings)
    try {
      window.electron?.ipcRenderer?.send(
        'set-window-vibrancy',
        appearanceSettings.transparencyEnabled
      )
    } catch {}
  }, [appearanceSettings])

  const updateAppearanceSettings = (changes) => {
    setAppearanceSettings(mergeAndSave('appearanceSettings', changes))
  }

  const [animationSettings, setAnimationSettings] = useState(() =>
    loadSaved('animationSettings', DEFAULT_ANIMATIONS, (saved) =>
      migrateAnimations({ ...DEFAULT_ANIMATIONS, ...saved })
    )
  )

  useEffect(() => {
    applyAnimationSettings(animationSettings)
  }, [animationSettings])

  const updateAnimationSettings = (changes) => {
    setAnimationSettings(mergeAndSave('animationSettings', changes))
  }

  const [keybindSettings, setKeybindSettings] = useState(() =>
    loadSaved('keybindSettings', DEFAULT_KEYBINDS, (saved) => ({ ...DEFAULT_KEYBINDS, ...saved }))
  )

  const updateKeybindSettings = (changes) => {
    setKeybindSettings(mergeAndSave('keybindSettings', changes))
  }

  // Mirror the current binds into the main process, which owns the global
  // (OS-wide) keyboard hook — on load and on every change.
  useEffect(() => {
    window.electron?.ipcRenderer?.send('keybinds:set', keybindSettings)
  }, [keybindSettings])

  // In-app shortcuts (tab navigation). Kept apart from keybindSettings because
  // main registers every entry of that object globally; these stay in the
  // renderer. A cleared shortcut is stored as null.
  const [appShortcutSettings, setAppShortcutSettings] = useState(() =>
    loadSaved('appShortcutSettings', DEFAULT_APP_SHORTCUTS, (saved) => ({
      ...DEFAULT_APP_SHORTCUTS,
      ...saved
    }))
  )

  const updateAppShortcutSettings = (changes) => {
    setAppShortcutSettings(mergeAndSave('appShortcutSettings', changes))
  }

  // migrateMicSettings merges over the defaults, so settings stored before a new key
  // was added still pick up a sensible value for it, then runs the scale migrations.
  const [micSettings, setMicSettings] = useState(() =>
    loadSaved('micSettings', DEFAULT_SETTINGS, migrateMicSettings)
  )

  // Per-sound state, keyed by sound id: 'off' | 'on' | 'pin'. Absent = 'on', so
  // only sounds the user has changed from the default are stored.
  const [soundState, setSoundStateObj] = useState(() => loadSaved('soundState', {}))

  // Mirror sound-state prefs into the (non-React) sounds module so playUiSound
  // can honour them — on load and on every change.
  useEffect(() => {
    setSoundStateMap(soundState)
  }, [soundState])

  // Per-notification toast state, keyed by the same sound id: false = banner
  // suppressed. Absent = shown, so only toasts the user turned off are stored.
  const [toastState, setToastStateObj] = useState(() => loadSaved('toastState', {}))

  useEffect(() => {
    setToastStateMap(toastState)
  }, [toastState])

  // Desktop notifications: the master switch (absent = on) and the per-row
  // toggles, keyed by the same sound id (absent = the row's `os` default, see
  // OS_DEFAULTS in lib/sounds.js), so only rows the user changed are stored.
  const [osNotifyEnabled, setOsNotifyEnabledState] = useState(
    () => localStorage.getItem('osNotifyEnabled') !== 'false'
  )
  const [osNotifyState, setOsNotifyStateObj] = useState(() => loadSaved('osNotifyState', {}))

  // The unread count on the taskbar icon, and the taskbar button flashing for a DM,
  // mention, poke or call (both absent = on).
  const [unreadBadge, setUnreadBadgeState] = useState(
    () => localStorage.getItem('unreadBadge') !== 'false'
  )
  const [taskbarFlash, setTaskbarFlashState] = useState(
    () => localStorage.getItem('taskbarFlash') !== 'false'
  )

  // Mirror them into the (non-React) modules that act on them, on load and on change.
  useEffect(() => {
    setOsNotifyPrefs({ enabled: osNotifyEnabled, rows: osNotifyState, flash: taskbarFlash })
  }, [osNotifyEnabled, osNotifyState, taskbarFlash])
  useEffect(() => {
    setBadgeEnabled(unreadBadge)
  }, [unreadBadge])

  const setUnreadBadge = (on) => {
    localStorage.setItem('unreadBadge', on ? 'true' : 'false')
    setUnreadBadgeState(!!on)
  }

  const setTaskbarFlash = (on) => {
    localStorage.setItem('taskbarFlash', on ? 'true' : 'false')
    setTaskbarFlashState(!!on)
  }

  const setOsNotifyEnabled = (enabled) => {
    localStorage.setItem('osNotifyEnabled', enabled ? 'true' : 'false')
    setOsNotifyEnabledState(!!enabled)
  }

  // `changes` is a map of soundId -> boolean (false = no desktop notification for it).
  const setOsNotifyState = (changes) => {
    setOsNotifyStateObj(mergeAndSave('osNotifyState', changes))
  }

  const [soundpack, setSoundpackState] = useState(() => localStorage.getItem('soundpack') || 'default')

  useEffect(() => {
    setActiveSoundpack(soundpack)
  }, [soundpack])

  const setSoundpack = (id) => {
    localStorage.setItem('soundpack', id)
    setSoundpackState(id)
  }

  // Notification-sound volume, 0..100 (separate from the voice master volume).
  const [soundVolume, setSoundVolumeState] = useState(() => {
    const raw = localStorage.getItem('soundVolume')
    const saved = Number(raw)
    // Absent → default 50; a saved 0 (muted) is honoured.
    return raw !== null && Number.isFinite(saved) ? Math.min(100, Math.max(0, saved)) : 50
  })

  useEffect(() => {
    setSoundVolume(soundVolume / 100)
  }, [soundVolume])

  const updateSoundVolume = (value) => {
    localStorage.setItem('soundVolume', String(value))
    setSoundVolumeState(value)
  }

  // `changes` is a map of soundId -> 'off'|'on'|'pin'; pass several to set a whole
  // section at once.
  const setSoundState = (changes) => {
    setSoundStateObj(mergeAndSave('soundState', changes))
  }

  // `changes` is a map of soundId -> boolean (false hides that notification's toast).
  const setToastState = (changes) => {
    setToastStateObj(mergeAndSave('toastState', changes))
  }

  // Push playback (output) settings into the media layer so they apply to any
  // audio already playing as well as future streams — on load and on change.
  useEffect(() => {
    const device = micSettings.outputDeviceId || 'default'
    setOutputDevice(device)
    setSoundOutputDevice(device)
  }, [micSettings.outputDeviceId])

  // Native voice's own choice of devices (the OS's device ids), which soup moves a native call
  // to (neither is a capture setting the browser path's republish sees); on load and on change,
  // as above. The output's name goes with it, for Chromium's own sounds to follow by label.
  useEffect(() => {
    setNativeInputDevice({ id: micSettings.nativeInputDeviceId || 'default' }).catch(() => {})
  }, [micSettings.nativeInputDeviceId])

  useEffect(() => {
    setNativeOutputDevice({
      id: micSettings.nativeOutputDeviceId || 'default',
      name: micSettings.nativeOutputDeviceName ?? null
    }).catch(() => {})
  }, [micSettings.nativeOutputDeviceId, micSettings.nativeOutputDeviceName])

  useEffect(() => {
    setMasterVolume((micSettings.outputVolume ?? 100) / 100)
  }, [micSettings.outputVolume])

  useEffect(() => {
    setStreamAttenuation({
      enabled: micSettings.streamAttenuationEnabled,
      amount: micSettings.streamAttenuation,
      others: micSettings.streamAttenuationOthers,
      self: micSettings.streamAttenuationSelf
    })
  }, [
    micSettings.streamAttenuationEnabled,
    micSettings.streamAttenuation,
    micSettings.streamAttenuationOthers,
    micSettings.streamAttenuationSelf
  ])

  const updateMicSettings = (newSettings) => {
    const merged = {
      ...micSettings,
      ...newSettings,
      // Always enforce hardcoded encoding constants
      sampleRate: AUDIO_SAMPLE_RATE,
      channelCount: AUDIO_CHANNEL_COUNT,
      bitrate: AUDIO_BITRATE
    }
    setMicSettings(merged)
    localStorage.setItem('micSettings', JSON.stringify(merged))
  }

  return (
    <SettingsContext.Provider
      value={{
        autoIdleSettings,
        updateAutoIdleSettings,
        micSettings,
        updateMicSettings,
        soundState,
        setSoundState,
        toastState,
        setToastState,
        osNotifyEnabled,
        setOsNotifyEnabled,
        osNotifyState,
        setOsNotifyState,
        unreadBadge,
        setUnreadBadge,
        taskbarFlash,
        setTaskbarFlash,
        soundpack,
        setSoundpack,
        soundVolume,
        updateSoundVolume,
        appearanceSettings,
        updateAppearanceSettings,
        animationSettings,
        updateAnimationSettings,
        keybindSettings,
        updateKeybindSettings,
        appShortcutSettings,
        updateAppShortcutSettings
      }}
    >
      {children}
    </SettingsContext.Provider>
  )
}

export function useSettings() {
  return useContext(SettingsContext)
}

// Whether a given animation category should actually run: master switch on, the
// category not 'off', and the OS isn't asking us to reduce motion.
export function useAnimationCategory(category) {
  const { animationSettings } = useSettings()
  return (
    animationSettings.enabled && animationSettings[category] !== 'off' && !prefersReducedMotion()
  )
}
