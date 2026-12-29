// Whether a call's voice goes through the native media engine's voice process, from
// PYLON_NATIVE_VOICE and the native media switch (nativeMediaSetting.js). Kept apart from
// mediaEngine.js, which imports Electron, so it can be tested.
//
// PYLON_NATIVE_VOICE wins when it is set:
//   on   native voice, whatever the setting says
//   off  no native voice, whatever the setting says
// Any other value is off, as for PYLON_NATIVE_SHARE. Unset (or empty), the setting decides.
// The sidecar says in its hello whether it carries voice at all; this only says whether to try.

// Whether the setting can do anything on this system: the sidecar carries voice on Windows and
// Linux only.
export function nativeVoiceSettingApplies({ platform }) {
  return platform === 'win32' || platform === 'linux'
}

// The override as given: 'on', 'off', 'invalid' (any other value, which counts as off), or
// null when PYLON_NATIVE_VOICE is unset or empty.
export function nativeVoiceOverride(env) {
  const raw = typeof env === 'string' ? env.trim() : ''
  if (raw === '') return null
  if (raw === 'on' || raw === 'off') return raw
  return 'invalid'
}

// Whether native voice is on.
//   env      the value of PYLON_NATIVE_VOICE (undefined when unset)
//   setting  the native media switch as stored (true only when on)
export function nativeVoiceEnabled({ env, setting }) {
  const override = nativeVoiceOverride(env)
  if (override == null) return setting === true
  return override === 'on'
}
