// When a sender starts stepping a share's or a webcam's codec down, and the test harness's way to
// keep the codec a sender chose (the rig's sender has software encoders only, so without it no
// test could send VP9 or AV1 for longer than a few seconds).
//   node --test src/renderer/src/lib/soup/senderCodecDowngrade.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  cameraFallbackDue,
  harnessKeepsSendCodec,
  screenDowngradeTrigger,
  setHarnessKeepSendCodec
} from './senderCodecDowngrade.js'

const STRIKES = 3

const screen = (overrides = {}) => ({
  active: true,
  hasProducer: true,
  paused: false,
  transition: false,
  coolingDown: false,
  codec: 'AV1',
  cpuStrikes: 0,
  stats: { hardware: true, qualityLimitationReason: 'none' },
  strikesNeeded: STRIKES,
  ...overrides
})

const camera = (overrides = {}) => ({
  transition: false,
  attempted: false,
  paused: false,
  hasProducer: true,
  mimeType: 'video/VP9',
  hardware: false,
  ...overrides
})

test.afterEach(() => setHarnessKeepSendCodec(false))

test('the keep switch starts off, and only true sets it', () => {
  assert.equal(harnessKeepsSendCodec(), false)
  setHarnessKeepSendCodec(true)
  assert.equal(harnessKeepsSendCodec(), true)
  setHarnessKeepSendCodec('yes')
  assert.equal(harnessKeepsSendCodec(), false)
})

test('a software encoder starts the share downgrade at once, and the keep switch stops it', () => {
  const stats = { hardware: false }
  const off = screenDowngradeTrigger(screen({ stats }))
  assert.equal(off.due, true)
  assert.equal(off.softwareEncoder, true)
  assert.equal(off.cpuStrikes, STRIKES)

  setHarnessKeepSendCodec(true)
  const on = screenDowngradeTrigger(screen({ stats, cpuStrikes: 1 }))
  assert.equal(on.due, false)
  assert.equal(on.cpuStrikes, 1, 'no strike is counted while the codec is kept')
})

test('sustained cpu limitation starts the share downgrade, and the keep switch stops it', () => {
  const stats = { hardware: true, qualityLimitationReason: 'cpu' }
  let strikes = 0
  let due = false
  for (let i = 0; i < STRIKES; i += 1) {
    const result = screenDowngradeTrigger(screen({ stats, cpuStrikes: strikes }))
    strikes = result.cpuStrikes
    due = result.due
  }
  assert.equal(strikes, STRIKES)
  assert.equal(due, true)

  setHarnessKeepSendCodec(true)
  strikes = 0
  for (let i = 0; i < STRIKES + 2; i += 1) {
    const result = screenDowngradeTrigger(screen({ stats, cpuStrikes: strikes }))
    strikes = result.cpuStrikes
    assert.equal(result.due, false)
  }
  assert.equal(strikes, 0)
})

test('one cpu-limited sample or none at all does not start the share downgrade', () => {
  const cpu = screenDowngradeTrigger(
    screen({ stats: { hardware: true, qualityLimitationReason: 'cpu' } })
  )
  assert.equal(cpu.due, false)
  assert.equal(cpu.cpuStrikes, 1)
  const calm = screenDowngradeTrigger(screen({ cpuStrikes: 2 }))
  assert.equal(calm.due, false)
  assert.equal(calm.cpuStrikes, 1, 'a calm sample decays the strikes')
})

test('a share that cannot step down yet leaves its strikes alone, kept codec or not', () => {
  const stats = { hardware: false }
  for (const gate of [
    { active: false },
    { hasProducer: false },
    { paused: true },
    { transition: true },
    { coolingDown: true },
    { codec: 'H264' }
  ]) {
    const result = screenDowngradeTrigger(screen({ stats, cpuStrikes: 1, ...gate }))
    assert.equal(result.due, false, JSON.stringify(gate))
    assert.equal(result.cpuStrikes, 1, JSON.stringify(gate))
  }
})

test('a software VP9 webcam starts its H264 fallback, and the keep switch stops it', () => {
  assert.equal(cameraFallbackDue(camera()), true)
  setHarnessKeepSendCodec(true)
  assert.equal(cameraFallbackDue(camera()), false)
  setHarnessKeepSendCodec(false)
  assert.equal(cameraFallbackDue(camera()), true, 'it comes back once the codec is not kept')
})

test('a webcam stays on its codec unless it is software VP9 with nothing under way', () => {
  for (const change of [
    { transition: true },
    { attempted: true },
    { paused: true },
    { hasProducer: false },
    { mimeType: 'video/H264' },
    { mimeType: undefined },
    { hardware: true },
    { hardware: undefined }
  ]) {
    assert.equal(cameraFallbackDue(camera(change)), false, JSON.stringify(change))
  }
})
