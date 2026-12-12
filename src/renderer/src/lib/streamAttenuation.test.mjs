import assert from 'node:assert/strict'
import test from 'node:test'

import {
  ATTACK_TIME_CONSTANT,
  RELEASE_HOLD_SECONDS,
  RELEASE_TIME_CONSTANT,
  applyRamp,
  detectorsNeeded,
  duckGain,
  duckTarget,
  normalizeAttenuation,
  rampPlan
} from './streamAttenuation.js'

const toDb = (gain) => 20 * Math.log10(gain)

// An AudioParam that records its automation calls in order.
function createFakeParam(value) {
  const calls = []
  return {
    value,
    calls,
    cancelScheduledValues: (time) => calls.push(['cancelScheduledValues', time]),
    setValueAtTime: (v, time) => calls.push(['setValueAtTime', v, time]),
    setTargetAtTime: (v, time, timeConstant) =>
      calls.push(['setTargetAtTime', v, time, timeConstant])
  }
}

const ON = { enabled: true, amount: 50, others: true, self: false }
const audible = () => true

test('attenuation settings default to switched off, amount 0, others on, self off', () => {
  const expected = { enabled: false, amount: 0, others: true, self: false }
  assert.deepEqual(normalizeAttenuation(), expected)
  assert.deepEqual(normalizeAttenuation(null), expected)
  assert.deepEqual(normalizeAttenuation({}), expected)
})

test('the attenuation switch is on only when it is true', () => {
  assert.equal(normalizeAttenuation({ enabled: true }).enabled, true)
  assert.equal(normalizeAttenuation({ enabled: false }).enabled, false)
  assert.equal(normalizeAttenuation({ enabled: 1 }).enabled, false)
  assert.equal(normalizeAttenuation({ enabled: 'true' }).enabled, false)
  assert.equal(normalizeAttenuation({ amount: 80 }).enabled, false, 'an amount alone is not on')
})

test('attenuation amount is clamped to 0..100 and anything not a number is off', () => {
  assert.equal(normalizeAttenuation({ amount: 35 }).amount, 35)
  assert.equal(normalizeAttenuation({ amount: -10 }).amount, 0)
  assert.equal(normalizeAttenuation({ amount: 250 }).amount, 100)
  assert.equal(normalizeAttenuation({ amount: Number.NaN }).amount, 0)
  assert.equal(normalizeAttenuation({ amount: Infinity }).amount, 0)
  assert.equal(normalizeAttenuation({ amount: 'loud' }).amount, 0)
  assert.equal(normalizeAttenuation({ amount: undefined }).amount, 0)
})

test('attenuation toggles are booleans: others only off when false, self only on when true', () => {
  assert.equal(normalizeAttenuation({ others: false }).others, false)
  assert.equal(normalizeAttenuation({ others: 0 }).others, true)
  assert.equal(normalizeAttenuation({ others: true }).others, true)
  assert.equal(normalizeAttenuation({ self: true }).self, true)
  assert.equal(normalizeAttenuation({ self: 1 }).self, false)
  assert.equal(normalizeAttenuation({ self: false }).self, false)
})

test('duck gain is squared: 50% is -12 dB, 80% -28 dB, 90% -40 dB, 100% silence', () => {
  assert.equal(duckGain(0), 1)
  assert.equal(duckGain(50), 0.25)
  assert.ok(Math.abs(toDb(duckGain(50)) - -12.04) < 0.01)
  assert.ok(Math.abs(toDb(duckGain(80)) - -27.96) < 0.01)
  assert.ok(Math.abs(toDb(duckGain(90)) - -40) < 0.01)
  assert.equal(duckGain(100), 0)
})

test('duck gain stays within 0..1 for amounts out of range', () => {
  assert.equal(duckGain(-50), 1)
  assert.equal(duckGain(150), 0)
  assert.equal(duckGain(Number.NaN), 1)
  assert.equal(duckGain(undefined), 1)
})

test('talking detectors are needed only while ducking for others can happen', () => {
  assert.equal(detectorsNeeded({ enabled: true, amount: 50, others: true, self: false }), true)
  assert.equal(detectorsNeeded({ enabled: true, amount: 0, others: true, self: true }), false)
  assert.equal(detectorsNeeded({ enabled: true, amount: 50, others: false, self: true }), false)
})

test('switched off, no talking detectors are needed whatever the amount', () => {
  for (const amount of [0, 1, 50, 100]) {
    assert.equal(
      detectorsNeeded({ enabled: false, amount, others: true, self: true }),
      false,
      `amount ${amount}`
    )
  }
  assert.equal(detectorsNeeded(normalizeAttenuation({ amount: 50 })), false)
})

test('an audible remote talker ducks the streams', () => {
  const target = duckTarget({
    settings: ON,
    deafened: false,
    selfTalking: false,
    talkers: [
      { clientId: 'a', talking: false },
      { clientId: 'b', talking: true }
    ],
    isClientAudible: audible
  })
  assert.equal(target, duckGain(50))
})

test('nobody talking leaves the streams at full level', () => {
  const target = duckTarget({
    settings: ON,
    deafened: false,
    selfTalking: false,
    talkers: [{ clientId: 'a', talking: false }],
    isClientAudible: audible
  })
  assert.equal(target, 1)
  assert.equal(
    duckTarget({
      settings: ON,
      deafened: false,
      selfTalking: false,
      talkers: [],
      isClientAudible: audible
    }),
    1
  )
})

test('a talker you have muted or turned to 0 does not duck', () => {
  const heard = []
  const target = duckTarget({
    settings: ON,
    deafened: false,
    selfTalking: false,
    talkers: [{ clientId: 'muted', talking: true }],
    isClientAudible: (clientId) => {
      heard.push(clientId)
      return false
    }
  })
  assert.equal(target, 1)
  assert.deepEqual(heard, ['muted'])
})

test('remote talkers do not duck while deafened', () => {
  const target = duckTarget({
    settings: ON,
    deafened: true,
    selfTalking: false,
    talkers: [{ clientId: 'a', talking: true }],
    isClientAudible: audible
  })
  assert.equal(target, 1)
})

test('remote talkers do not duck with "when others speak" off', () => {
  const target = duckTarget({
    settings: { enabled: true, amount: 50, others: false, self: true },
    deafened: false,
    selfTalking: false,
    talkers: [{ clientId: 'a', talking: true }],
    isClientAudible: audible
  })
  assert.equal(target, 1)
})

test('your own talking ducks only with "when I speak" on', () => {
  const quiet = [{ clientId: 'a', talking: false }]
  const withSelf = { enabled: true, amount: 80, others: true, self: true }
  assert.equal(
    duckTarget({
      settings: withSelf,
      deafened: false,
      selfTalking: true,
      talkers: quiet,
      isClientAudible: audible
    }),
    duckGain(80)
  )
  assert.equal(
    duckTarget({
      settings: ON,
      deafened: false,
      selfTalking: true,
      talkers: quiet,
      isClientAudible: audible
    }),
    1
  )
  assert.equal(
    duckTarget({
      settings: { enabled: true, amount: 80, others: false, self: true },
      deafened: true,
      selfTalking: true,
      talkers: quiet,
      isClientAudible: audible
    }),
    duckGain(80),
    'deafen only hides other people'
  )
})

test('switched off, nothing ducks whatever the amount', () => {
  for (const amount of [1, 50, 80, 100]) {
    const target = duckTarget({
      settings: { enabled: false, amount, others: true, self: true },
      deafened: false,
      selfTalking: true,
      talkers: [{ clientId: 'a', talking: true }],
      isClientAudible: audible
    })
    assert.equal(target, 1, `amount ${amount}`)
  }
})

test('switched on, an amount of 0 never ducks', () => {
  const target = duckTarget({
    settings: { enabled: true, amount: 0, others: true, self: true },
    deafened: false,
    selfTalking: true,
    talkers: [{ clientId: 'a', talking: true }],
    isClientAudible: audible
  })
  assert.equal(target, 1)
})

test('talkers may be any iterable', () => {
  const talkers = new Map([['a', { clientId: 'a', talking: true }]]).values()
  const target = duckTarget({
    settings: ON,
    deafened: false,
    selfTalking: false,
    talkers,
    isClientAudible: audible
  })
  assert.equal(target, duckGain(50))
})

test('ramp plan schedules nothing for a target already scheduled', () => {
  assert.equal(rampPlan(1, 1), null)
  assert.equal(rampPlan(0.25, 0.25), null)
})

test('ramp plan ducks at once and releases after the hold', () => {
  assert.deepEqual(rampPlan(1, 0.25), {
    target: 0.25,
    delay: 0,
    timeConstant: ATTACK_TIME_CONSTANT
  })
  assert.deepEqual(rampPlan(0.25, 1), {
    target: 1,
    delay: RELEASE_HOLD_SECONDS,
    timeConstant: RELEASE_TIME_CONSTANT
  })
  assert.equal(rampPlan(0.25, 0.04).delay, 0, 'a deeper duck is an attack')
  assert.equal(rampPlan(0.04, 0.25).delay, RELEASE_HOLD_SECONDS, 'a shallower one a release')
})

test('ramp timing: 40 ms attack, 800 ms hold, 350 ms release', () => {
  assert.equal(ATTACK_TIME_CONSTANT, 0.04)
  assert.equal(RELEASE_HOLD_SECONDS, 0.8)
  assert.equal(RELEASE_TIME_CONSTANT, 0.35)
})

test('applying a ramp anchors at the reached value before heading for the target', () => {
  const param = createFakeParam(0.6)
  applyRamp(param, 10, rampPlan(1, 0.25))
  assert.deepEqual(param.calls, [
    ['cancelScheduledValues', 10],
    ['setValueAtTime', 0.6, 10],
    ['setTargetAtTime', 0.25, 10, ATTACK_TIME_CONSTANT]
  ])
})

test('applying a release starts it after the hold, holding the reached value until then', () => {
  const param = createFakeParam(0.3)
  applyRamp(param, 5, rampPlan(0.25, 1))
  assert.deepEqual(param.calls, [
    ['cancelScheduledValues', 5],
    ['setValueAtTime', 0.3, 5],
    ['setTargetAtTime', 1, 5 + RELEASE_HOLD_SECONDS, RELEASE_TIME_CONSTANT]
  ])
})
