// When a sender starts stepping the codec of a screen share or a webcam down. No browser API
// here, so node:test drives it (senderCodecDowngrade.test.mjs).

// The test harness's own input: while set, a sender keeps the codec it chose, whatever its
// encoder or the cpu does. The rig's sender has software encoders only, and the downgrades below
// would take a VP9 or AV1 share down to H264 within seconds. Held in memory only; nothing a user
// can reach sets it (the test hooks, installed only under the harness, are its one setter).
let harnessKeepSendCodec = false

export function setHarnessKeepSendCodec(on) {
  harnessKeepSendCodec = on === true
}

// The one place the switch is read: both downgrades ask it.
export function harnessKeepsSendCodec() {
  return harnessKeepSendCodec
}

// Whether the screen share's stats start a downgrade, and the strikes that follow from them: a
// software encoder is due at once, a cpu-limited encoder after `strikesNeeded` samples in a row
// (a calm sample takes one strike back, so oscillation cannot avoid a needed step forever). A
// share that cannot step down now (not active, no producer, paused, a transition under way, in a
// cooldown, already on the lightest codec) and a kept codec leave the strikes as they were.
export function screenDowngradeTrigger({
  active,
  hasProducer,
  paused,
  transition,
  coolingDown,
  codec,
  cpuStrikes,
  stats,
  strikesNeeded
}) {
  const unchanged = { due: false, softwareEncoder: false, cpuStrikes }
  if (!active || !hasProducer || paused || transition || coolingDown) return unchanged
  if (codec === 'H264') return unchanged
  if (harnessKeepsSendCodec()) return unchanged

  const softwareEncoder = stats.hardware === false
  const strikes = softwareEncoder
    ? strikesNeeded
    : stats.qualityLimitationReason === 'cpu'
      ? cpuStrikes + 1
      : Math.max(0, cpuStrikes - 1)
  return { due: strikes >= strikesNeeded, softwareEncoder, cpuStrikes: strikes }
}

// Whether a webcam on VP9 starts its fallback to H264: only a measured software encoder, once,
// with no transition under way.
export function cameraFallbackDue({
  transition,
  attempted,
  paused,
  hasProducer,
  mimeType,
  hardware
}) {
  if (transition || attempted || paused || !hasProducer) return false
  if (!/^video\/vp9$/i.test(mimeType ?? '')) return false
  if (harnessKeepsSendCodec()) return false
  return hardware === false
}
