// Stream attenuation: the audio of every watched stream plays quieter while
// someone in the voice channel talks. When to duck, by how much, and the gain
// automation, with no browser imports, so node:test can drive them;
// soup/playback.js owns the nodes and the detectors.

// Seconds. The duck comes in fast: detection already lags speech by one to
// three 40 ms ticks. It goes out slowly and only after a hold, on top of the
// detector's own 250 ms, so sentence pauses and turn-taking gaps don't pump.
export const ATTACK_TIME_CONSTANT = 0.04
export const RELEASE_HOLD_SECONDS = 0.8
export const RELEASE_TIME_CONSTANT = 0.35

// The switch is on only when it is true, so a missing one is off. The amount is
// "lower stream audio by N%", 0..100, and 0 lowers nothing.
export function normalizeAttenuation(settings) {
  const amount = Number(settings?.amount)
  return {
    enabled: settings?.enabled === true,
    amount: Number.isFinite(amount) ? Math.min(100, Math.max(0, amount)) : 0,
    others: settings?.others !== false,
    self: settings?.self === true
  }
}

// Squared, so the slider moves evenly by ear: 50% is -12 dB, 80% -28 dB,
// 90% -40 dB and 100% silence. An amount that isn't a number is off.
export function duckGain(amount) {
  const level = 1 - Number(amount) / 100
  if (!Number.isFinite(level)) return 1
  return Math.min(1, Math.max(0, level)) ** 2
}

// Detecting other people's talking only pays off when it can duck.
export function detectorsNeeded(settings) {
  return settings.enabled && settings.amount > 0 && settings.others
}

// The stream gain for this moment: 1 while switched off or at 0%. `talkers`
// are the remote mics, each { clientId, talking }. Someone you can't hear
// (deafened, or muted or at 0 for you) doesn't duck. Whether any stream audio
// is playing doesn't matter: the gain only carries stream audio, and a stream
// that starts mid-sentence then starts already lowered.
export function duckTarget({ settings, deafened, selfTalking, talkers, isClientAudible }) {
  if (!settings.enabled || !(settings.amount > 0)) return 1
  let ducked = settings.self && selfTalking
  if (!ducked && settings.others && !deafened) {
    for (const { clientId, talking } of talkers) {
      if (talking && isClientAudible(clientId)) {
        ducked = true
        break
      }
    }
  }
  return ducked ? duckGain(settings.amount) : 1
}

// Planned from the last scheduled target, not the gain's current value, so a
// target that is already on its way schedules nothing. Lower is a duck (attack
// now), higher a release (after the hold).
export function rampPlan(previousTarget, nextTarget) {
  if (previousTarget === nextTarget) return null
  if (nextTarget < previousTarget) {
    return { target: nextTarget, delay: 0, timeConstant: ATTACK_TIME_CONSTANT }
  }
  return { target: nextTarget, delay: RELEASE_HOLD_SECONDS, timeConstant: RELEASE_TIME_CONSTANT }
}

// Anchor at the value the gain has actually reached, then head for the target.
// cancelScheduledValues alone would snap back to the last explicitly scheduled
// value. The anchor also holds until a delayed release starts, so a release
// during an unfinished attack waits at the partial value, and a new duck during
// the hold cancels the pending release.
export function applyRamp(param, now, plan) {
  const current = param.value
  param.cancelScheduledValues(now)
  param.setValueAtTime(current, now)
  param.setTargetAtTime(plan.target, now + plan.delay, plan.timeConstant)
}
