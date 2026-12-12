// The codecs a screen share tries, best first, on each path.
//   node --test src/renderer/src/lib/soup/nativeCodec.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  nativeCodecLabel,
  nativeCodecMime,
  nativeOpenRetryCodec,
  nextNativeCodec,
  preferredCodecsSeenSoftware,
  screenCodecOrder,
  screenPreference,
  screenSoftwareMark,
  sidecarCodecName
} from './nativeCodec.js'

const EVERY = ['Av1', 'Vp9', 'H264High', 'H264', 'Vp8']
const allowAll = () => true
const allowOnly = (...names) => {
  const allowed = (name) => names.includes(name)
  allowed.label = names.join('+')
  return allowed
}
allowAll.label = 'all'
const noHigh = allowOnly('Av1', 'Vp9', 'H264', 'Vp8')
const noAv1 = allowOnly('Vp9', 'H264High', 'H264', 'Vp8')
const noH264 = allowOnly('Av1', 'Vp9', 'Vp8')
const h264Only = allowOnly('H264')

// The native path's canSend, from a sidecar's hello.codecs (null: no hello yet).
const sidecar = (codecs) => (name) =>
  !Array.isArray(codecs) || codecs.includes(sidecarCodecName(name))

const native = (codecPref, envCodec, codecs, allowed = allowAll) =>
  screenCodecOrder({ path: 'native', codecPref, envCodec, allowed, canSend: sidecar(codecs) })
const chromium = (
  codecPref,
  envCodec,
  { allowed = allowAll, canSend = allowAll, soft = [] } = {}
) =>
  screenCodecOrder({ path: 'chromium', codecPref, envCodec, allowed, canSend, softwareSeen: soft })

// ─── Chromium ────────────────────────────────────────────────────

const CHROMIUM_ROWS = [
  // no preference: AV1, VP9, then H264 High before Baseline, VP8 last
  ['auto', null, allowAll, EVERY],
  ['auto', null, noHigh, ['Av1', 'Vp9', 'H264', 'Vp8']],
  ['auto', null, noAv1, ['Vp9', 'H264High', 'H264', 'Vp8']],
  // H.264 means High, then Baseline, then the rest in their usual order
  ['h264', null, allowAll, ['H264High', 'H264', 'Av1', 'Vp9', 'Vp8']],
  ['h264', null, noHigh, ['H264', 'Av1', 'Vp9', 'Vp8']],
  ['h264', null, noH264, ['Av1', 'Vp9', 'Vp8']],
  ['h264', null, h264Only, ['H264']],
  // AV1 first, then the rest
  ['av1', null, allowAll, EVERY],
  ['av1', null, noAv1, ['Vp9', 'H264High', 'H264', 'Vp8']],
  ['av1', null, noHigh, ['Av1', 'Vp9', 'H264', 'Vp8']],
  // the variable, as the picker's choice
  ['auto', 'VP9', allowAll, ['Vp9', 'Av1', 'H264High', 'H264', 'Vp8']],
  // VP8 is last unless it is the preference
  ['auto', 'VP8', allowAll, ['Vp8', 'Av1', 'Vp9', 'H264High', 'H264']],
  ['auto', 'H264', allowAll, ['H264High', 'H264', 'Av1', 'Vp9', 'Vp8']],
  ['auto', 'AV1', noAv1, ['Vp9', 'H264High', 'H264', 'Vp8']],
  // the picker wins over the variable when it is not automatic
  ['h264', 'AV1', allowAll, ['H264High', 'H264', 'Av1', 'Vp9', 'Vp8']],
  ['av1', 'VP8', allowAll, EVERY],
  // a value nobody can express counts as no preference
  ['something', 'nonsense', allowAll, EVERY]
]

for (const [codecPref, envCodec, allowed, want] of CHROMIUM_ROWS) {
  test(`chromium, picker ${codecPref}, env ${envCodec}, channel ${allowed.label}`, () => {
    assert.deepEqual(chromium(codecPref, envCodec, { allowed }), want)
  })
}

test('chromium leaves out what the device cannot send', () => {
  const noHighEntry = (name) => name !== 'H264High'
  assert.deepEqual(chromium('h264', null, { canSend: noHighEntry }), ['H264', 'Av1', 'Vp9', 'Vp8'])
  assert.deepEqual(chromium('auto', null, { canSend: (name) => name === 'Vp8' }), ['Vp8'])
  assert.deepEqual(chromium('auto', null, { canSend: () => false }), [])
})

test('chromium: a codec seen as a software encoder goes behind every other but VP8', () => {
  // AV1 and VP9 are marked together. VP8 stays last: it is a software encoder too.
  const av1Vp9 = ['Av1', 'Vp9']
  const behindAv1Vp9 = ['H264High', 'H264', 'Av1', 'Vp9', 'Vp8']
  assert.deepEqual(chromium('auto', null, { soft: av1Vp9 }), behindAv1Vp9)
  assert.deepEqual(chromium('av1', null, { soft: av1Vp9 }), behindAv1Vp9)
  assert.deepEqual(chromium('auto', 'AV1', { soft: av1Vp9 }), behindAv1Vp9)
  assert.deepEqual(chromium('h264', null, { soft: av1Vp9 }), behindAv1Vp9)
  // High on its own mark.
  assert.deepEqual(chromium('auto', null, { soft: ['H264High'] }), [
    'Av1',
    'Vp9',
    'H264',
    'H264High',
    'Vp8'
  ])
  assert.deepEqual(chromium('h264', null, { soft: ['H264High'] }), [
    'H264',
    'Av1',
    'Vp9',
    'H264High',
    'Vp8'
  ])
  // Both marks.
  assert.deepEqual(chromium('auto', null, { soft: [...av1Vp9, 'H264High'] }), [
    'H264',
    'Av1',
    'Vp9',
    'H264High',
    'Vp8'
  ])
  // VP8 preferred stays first, ahead of the marked codecs; marked without a preference, last.
  assert.deepEqual(chromium('auto', 'VP8', { soft: av1Vp9 }), [
    'Vp8',
    'H264High',
    'H264',
    'Av1',
    'Vp9'
  ])
  assert.deepEqual(chromium('auto', null, { soft: ['Vp8'] }), EVERY)
  // Marked codecs are still left out when the channel does not allow them.
  assert.deepEqual(chromium('av1', null, { soft: av1Vp9, allowed: noAv1 }), [
    'H264High',
    'H264',
    'Vp9',
    'Vp8'
  ])
})

test('which preferred codecs a software mark pushes back', () => {
  const soft = ['Av1', 'Vp9']
  assert.deepEqual(preferredCodecsSeenSoftware({ codecPref: 'av1', softwareSeen: soft }), ['Av1'])
  assert.deepEqual(preferredCodecsSeenSoftware({ envCodec: 'AV1', softwareSeen: soft }), ['Av1'])
  assert.deepEqual(preferredCodecsSeenSoftware({ envCodec: 'VP9', softwareSeen: soft }), ['Vp9'])
  assert.deepEqual(preferredCodecsSeenSoftware({ codecPref: 'h264', softwareSeen: soft }), [])
  assert.deepEqual(preferredCodecsSeenSoftware({ codecPref: 'h264', softwareSeen: ['H264High'] }), [
    'H264High'
  ])
  // No preference, nothing to say.
  assert.deepEqual(preferredCodecsSeenSoftware({ codecPref: 'auto', softwareSeen: soft }), [])
  assert.deepEqual(preferredCodecsSeenSoftware(), [])
})

test('a software High encoder marks the session only when the share started on High', () => {
  assert.equal(screenSoftwareMark('H264High', { firstOfShare: true }), 'H264High')
  // Reached by a step-down within the share: the share still steps down, the session keeps High.
  assert.equal(screenSoftwareMark('H264High', { firstOfShare: false }), null)
  assert.equal(screenSoftwareMark('H264High'), null)
})

test('a software AV1, VP9 or VP8 encoder marks AV1 and VP9 however the share reached it', () => {
  for (const codec of ['Av1', 'Vp9', 'Vp8']) {
    assert.equal(screenSoftwareMark(codec, { firstOfShare: true }), 'Av1Vp9', codec)
    assert.equal(screenSoftwareMark(codec, { firstOfShare: false }), 'Av1Vp9', codec)
  }
  // A producer on the router's default codec has no name.
  assert.equal(screenSoftwareMark(null, { firstOfShare: true }), 'Av1Vp9')
})

// ─── Native ──────────────────────────────────────────────────────

const HIGH_AV1 = ['H264', 'H264High', 'AV1']
const HIGH = ['H264', 'H264High']
// Older sidecars, without High.
const OLD = ['H264']
const OLD_AV1 = ['H264', 'AV1']

const NATIVE_ROWS = [
  // no preference: High, then Baseline; never AV1
  ['auto', null, HIGH_AV1, allowAll, ['H264High', 'H264']],
  ['auto', null, HIGH, allowAll, ['H264High', 'H264']],
  ['auto', null, OLD, allowAll, ['H264']],
  ['auto', null, OLD_AV1, allowAll, ['H264']],
  ['auto', null, null, allowAll, ['H264High', 'H264']],
  ['auto', null, HIGH_AV1, noHigh, ['H264']],
  ['auto', null, HIGH_AV1, noH264, []],
  // H.264: the same
  ['h264', null, HIGH_AV1, allowAll, ['H264High', 'H264']],
  ['h264', null, OLD, allowAll, ['H264']],
  ['h264', null, HIGH, noHigh, ['H264']],
  ['h264', null, HIGH_AV1, noH264, []],
  // AV1 first where the sidecar has it, else still native on H264
  ['av1', null, HIGH_AV1, allowAll, ['Av1', 'H264High', 'H264']],
  ['av1', null, OLD_AV1, allowAll, ['Av1', 'H264']],
  ['av1', null, HIGH, allowAll, ['H264High', 'H264']],
  ['av1', null, OLD, allowAll, ['H264']],
  ['av1', null, HIGH_AV1, noAv1, ['H264High', 'H264']],
  ['av1', null, HIGH_AV1, noHigh, ['Av1', 'H264']],
  ['av1', null, HIGH_AV1, noH264, ['Av1']],
  ['av1', null, HIGH, noH264, []],
  // no hello yet: every name kept, main checks at open
  ['av1', null, null, allowAll, ['Av1', 'H264High', 'H264']],
  ['av1', null, null, noAv1, ['H264High', 'H264']],
  // the variable, as the picker's choice
  ['auto', 'AV1', HIGH_AV1, allowAll, ['Av1', 'H264High', 'H264']],
  ['auto', 'AV1', HIGH, allowAll, ['H264High', 'H264']],
  ['auto', 'H264', HIGH_AV1, allowAll, ['H264High', 'H264']],
  // VP9 and VP8, which the sidecar has not got: H264, still native
  ['auto', 'VP9', HIGH_AV1, allowAll, ['H264High', 'H264']],
  ['auto', 'VP8', OLD, allowAll, ['H264']],
  // the picker wins over the variable when it is not automatic
  ['h264', 'AV1', HIGH_AV1, allowAll, ['H264High', 'H264']],
  ['av1', 'H264', HIGH_AV1, allowAll, ['Av1', 'H264High', 'H264']],
  ['something', 'nonsense', HIGH_AV1, allowAll, ['H264High', 'H264']]
]

for (const [codecPref, envCodec, codecs, allowed, want] of NATIVE_ROWS) {
  const lists = codecs ? codecs.join('+') : 'no hello'
  test(`native, picker ${codecPref}, env ${envCodec}, sidecar ${lists}, channel ${allowed.label}`, () => {
    assert.deepEqual(native(codecPref, envCodec, codecs, allowed), want)
  })
}

test('native ignores what Chromium saw as software', () => {
  assert.deepEqual(
    screenCodecOrder({
      path: 'native',
      codecPref: 'av1',
      softwareSeen: ['Av1', 'Vp9', 'H264High']
    }),
    ['Av1', 'H264High', 'H264']
  )
})

test('a preference the channel does not allow is never returned', () => {
  for (const path of ['native', 'chromium']) {
    for (const codecPref of ['auto', 'h264', 'av1']) {
      const order = screenCodecOrder({ path, codecPref, allowed: noAv1 })
      assert.equal(order.includes('Av1'), false, `${path} ${codecPref}`)
    }
  }
})

test('the channel and the sender are asked by codec name', () => {
  const asked = []
  screenCodecOrder({
    path: 'native',
    codecPref: 'av1',
    allowed: (name) => {
      asked.push(name)
      return true
    }
  })
  assert.deepEqual(asked, ['Av1', 'H264High', 'H264'])
})

test('defaults: chromium, no preference, nothing known', () => {
  assert.deepEqual(screenCodecOrder(), EVERY)
  assert.deepEqual(screenCodecOrder({ path: 'native' }), ['H264High', 'H264'])
})

test('screenPreference', () => {
  assert.equal(screenPreference('auto', null), null)
  assert.equal(screenPreference('h264', 'AV1'), 'H264')
  assert.equal(screenPreference('auto', 'AV1'), 'AV1')
  assert.equal(screenPreference(undefined, ' vp9 '), 'VP9')
  assert.equal(screenPreference('auto', 'H265'), null)
})

test('sidecar names, mime types and labels', () => {
  assert.equal(sidecarCodecName('Av1'), 'AV1')
  assert.equal(sidecarCodecName('H264High'), 'H264High')
  assert.equal(sidecarCodecName('H264'), 'H264')
  assert.equal(sidecarCodecName('Vp9'), null)
  assert.equal(sidecarCodecName(undefined), null)
  assert.equal(nativeCodecMime('H264'), 'video/h264')
  assert.equal(nativeCodecMime('H264High'), 'video/h264')
  assert.equal(nativeCodecMime('AV1'), 'video/av1')
  assert.equal(nativeCodecMime('VP9'), null)
  assert.equal(nativeCodecMime(undefined), null)
  assert.equal(nativeCodecLabel('H264High'), 'H264 High')
  assert.equal(nativeCodecLabel('H264'), 'H264')
  assert.equal(nativeCodecLabel('AV1'), 'AV1')
})

test('after an encoder that did not open, the next codec in the order the share started with', () => {
  const order = ['Av1', 'H264High', 'H264']
  // Named as the sidecar names them.
  assert.equal(nextNativeCodec(order, 'AV1'), 'H264High')
  assert.equal(nextNativeCodec(order, 'H264High'), 'H264')
  assert.equal(nextNativeCodec(order, 'H264'), null)
  // One the channel no longer allows is passed over.
  assert.equal(nextNativeCodec(order, 'AV1', noHigh), 'H264')
  assert.equal(nextNativeCodec(order, 'AV1', allowOnly('Av1')), null)
  // A codec the share did not start with, or no order: nothing.
  assert.equal(nextNativeCodec(['H264High', 'H264'], 'AV1'), null)
  assert.equal(nextNativeCodec(order, 'Av1'), null)
  assert.equal(nextNativeCodec(null, 'H264High'), null)
})

// A failed open as the renderer gets it from main over IPC, with the Windows sidecar's message.
const windowsOpenError = (encoder, adapter = 'Intel(R) UHD Graphics 620') =>
  "Error invoking remote method 'mediaengine:open': Error: open: source: " +
  `${encoder} on ${adapter}: open ${encoder}: Generic error in an external library (-542398533)`
const retry = (fields) =>
  nativeOpenRetryCodec({
    platform: 'win32',
    order: ['H264High', 'H264'],
    failed: 'H264High',
    ...fields
  })

test('on Windows an encoder that would not open in the codec asked for opens the next one', () => {
  assert.equal(retry({ message: windowsOpenError('h264_qsv') }), 'H264')
  assert.equal(
    retry({ message: windowsOpenError('h264_nvenc', 'NVIDIA GeForce GTX 1080 Ti') }),
    'H264'
  )
  // Main's own message, without the IPC's words in front.
  assert.equal(
    retry({ message: 'open: source: h264_qsv on Intel: open h264_qsv: Invalid argument (-22)' }),
    'H264'
  )
  // An adapter whose name has a colon in it.
  assert.equal(retry({ message: windowsOpenError('h264_qsv', 'Intel: Arc A380') }), 'H264')
  // A preferred AV1 the sidecar opened goes on down the order.
  assert.equal(
    retry({
      message: windowsOpenError('h264_qsv'),
      order: ['Av1', 'H264High', 'H264'],
      failed: 'AV1'
    }),
    'H264High'
  )
})

test('only on Windows is a failed open tried again in another codec', () => {
  for (const platform of ['linux', 'darwin', undefined, null]) {
    assert.equal(retry({ platform, message: windowsOpenError('h264_qsv') }), null, String(platform))
  }
})

test('a failed open that is not the encoder refusing the codec goes to Chromium', () => {
  for (const message of [
    // The same FFmpeg cannot have the encoder for another codec either.
    "Error invoking remote method 'mediaengine:open': Error: open: source: h264_qsv on Intel: this FFmpeg has no h264_qsv encoder",
    // Options the encoder did not take, whatever the codec.
    'open: source: h264_nvenc on NVIDIA: h264_nvenc did not take ["reconfig_idr"]: FFmpeg without nvenc-reconfig-no-idr.patch?',
    'open: source: h264_qsv on Intel: Quick Sync device from the D3D11 device: Generic error (-1)',
    'open: source: invalid parameters: size 8x8 is not in 16 to 4096',
    'open: invalid parameters: router has no H264High (no H264 entry with a High profile-level-id)',
    'media engine exited (1)',
    'media engine open timed out',
    // An encoder that opened again during a share is not the open.
    'h264_qsv on Intel: open h264_qsv: Invalid argument (-22)',
    // One encoder's name in front, another's open: not a message the sidecar writes.
    'open: source: h264_qsv on Intel: open h264_nvenc: Invalid argument (-22)',
    '',
    undefined
  ]) {
    assert.equal(retry({ message }), null, String(message))
  }
})

test('a failed open on Windows with no codec left that the channel allows goes to Chromium', () => {
  const message = windowsOpenError('h264_qsv')
  assert.equal(retry({ message, failed: 'H264' }), null)
  assert.equal(retry({ message, allowed: allowOnly('H264High') }), null)
  // A codec the channel stopped allowing since the share started is passed over.
  assert.equal(
    retry({ message, order: ['Av1', 'H264High', 'H264'], failed: 'AV1', allowed: noHigh }),
    'H264'
  )
  assert.equal(retry({ message, order: null }), null)
  assert.equal(retry({ message, failed: 'AV1' }), null)
})
