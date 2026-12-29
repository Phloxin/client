// The one stored switch for all native media (nativeMedia in app-settings.json): voice,
// received video, share sound and shares sent natively. Kept apart from index.js, which
// imports Electron, so it can be tested.
//
// The switch only says "try native". Each part still checks for itself whether it can run:
// the platform rules (nativeVoiceSetting.js, nativeShareSource.js), the sidecar's hello, and
// its own environment override for the test harness (PYLON_NATIVE_VOICE, PYLON_NATIVE_SHARE).

// Whether the switch is on in settings as read from app-settings.json (true only when on;
// absent means off).
export function nativeMediaOn(settings) {
  return settings?.nativeMedia === true
}

// What app-settings.json should hold once the switch is carried over from the two older
// switches (nativeVoice and nativeScreenShare), or null when nothing needs writing: the switch
// is already stored, whatever its value, or neither older key is. Run at startup, before
// anything reads the settings. A user who had native voice on starts with the switch on;
// every other case starts with it off, so nobody is moved onto native voice without having
// chosen it (native screen share alone gives off). Both outcomes are written as an explicit
// true or false: a stored false is what stops the next start from carrying an old
// nativeVoice: true over again after the user switched off. The older keys are left exactly as
// they are, because an older build on the same profile still reads them.
export function carryOverNativeMedia(stored) {
  if (stored == null || typeof stored !== 'object' || Array.isArray(stored)) return null
  if ('nativeMedia' in stored) return null
  if (!('nativeVoice' in stored) && !('nativeScreenShare' in stored)) return null
  return { ...stored, nativeMedia: stored.nativeVoice === true }
}
