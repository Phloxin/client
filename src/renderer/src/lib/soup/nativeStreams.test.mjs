// Which received pictures and streams' sounds the native call takes, and the one failure path
// (nativeStreams.js). The failure path against the fake voice process is in
// nativeVoiceCall.test.mjs.
//   node --test src/renderer/src/lib/soup/nativeStreams.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  NATIVE_STREAM_FALLBACK,
  createNativeStreamFailures,
  harnessKeepsReceiveOnChromium,
  picturePath,
  setHarnessReceiveOnChromium,
  sidecarCodec,
  streamFailureKey,
  videoSinkKind
} from './nativeStreams.js'
import { SourceType } from './protocol.js'

const both = { hardware: true, software: true }
const FULL = {
  decode: [
    { codec: 'H264', ...both },
    { codec: 'H264High', ...both },
    { codec: 'VP9', ...both },
    { codec: 'AV1', ...both }
  ],
  surfaces: true
}
const share = (codec) => ({ kind: SourceType.Stream, codec, streamKey: 'k', node: '9:6' })
const webcam = (codec) => ({ kind: SourceType.Webcam, codec, streamKey: null, node: '9:8' })
const quiet = { warn: () => {}, log: () => {} }

test('a share in H264, H264High, VP9 or AV1 and a webcam in H264 or VP9 go native; VP8 and an AV1 webcam stay', () => {
  for (const codec of ['H264', 'H264High', 'Vp9', 'Av1']) {
    assert.equal(picturePath(share(codec), FULL), 'native', `share ${codec}`)
  }
  for (const codec of ['H264', 'Vp9']) {
    assert.equal(picturePath(webcam(codec), FULL), 'native', `webcam ${codec}`)
  }
  // This app sends an AV1 webcam in spatial layers, which the process does not receive.
  for (const codec of ['Av1', 'Vp8', 'H264High']) {
    assert.equal(picturePath(webcam(codec), FULL), 'chromium', `webcam ${codec}`)
  }
  assert.equal(picturePath(share('Vp8'), FULL), 'chromium')
  assert.equal(picturePath(share(null), FULL), 'chromium')
  assert.equal(picturePath({ kind: SourceType.Microphone, codec: null }, FULL), 'chromium')
})

test('without video, surfaces or a decoder for the codec, every picture stays with Chromium', () => {
  assert.equal(picturePath(share('Av1'), null), 'chromium')
  assert.equal(picturePath(share('Av1'), { ...FULL, surfaces: false }), 'chromium')
  const noAv1 = { decode: FULL.decode.filter((entry) => entry.codec !== 'AV1'), surfaces: true }
  assert.equal(picturePath(share('Av1'), noAv1), 'chromium')
  assert.equal(picturePath(share('H264'), noAv1), 'native')
  // A VP9 webcam's spatial layers need software; a share takes either decoder.
  const vp9Hardware = {
    decode: [{ codec: 'VP9', hardware: true, software: false }],
    surfaces: true
  }
  assert.equal(picturePath(webcam('Vp9'), vp9Hardware), 'chromium')
  assert.equal(picturePath(share('Vp9'), vp9Hardware), 'native')
  const h264Software = {
    decode: [{ codec: 'H264', hardware: false, software: true }],
    surfaces: true
  }
  assert.equal(picturePath(webcam('H264'), h264Software), 'native')
  const listedNone = {
    decode: [{ codec: 'H264', hardware: false, software: false }],
    surfaces: true
  }
  assert.equal(picturePath(share('H264'), listedNone), 'chromium')
})

test("names: the source list's codecs as the sidecar's, a picture's sink kind, a stream's failure key", () => {
  assert.equal(sidecarCodec('Vp9'), 'VP9')
  assert.equal(sidecarCodec('Av1'), 'AV1')
  assert.equal(sidecarCodec('Vp8'), null)
  assert.equal(videoSinkKind(SourceType.Webcam), 'webcam')
  assert.equal(videoSinkKind(SourceType.Stream), 'stream')
  assert.equal(videoSinkKind(SourceType.StreamAudio), null)
  // A share's picture and sound share their stream's key; a webcam is keyed by its source.
  assert.equal(streamFailureKey(share('Av1')), 'k')
  assert.equal(streamFailureKey({ kind: SourceType.StreamAudio, streamKey: 'k', node: '9:7' }), 'k')
  assert.equal(streamFailureKey(webcam('H264')), '9:8')
  assert.equal(streamFailureKey(null), null)
})

test('the switch is on: a failed stream moves to Chromium unless a test injects otherwise', () => {
  assert.equal(NATIVE_STREAM_FALLBACK, true)
  const failures = createNativeStreamFailures({
    release: () => {},
    receive: () => {},
    showFailed: () => {},
    log: quiet
  })
  assert.equal(failures.fallback, true)
})

for (const fallback of [true, false]) {
  test(`fallback ${fallback ? 'on' : 'off'}: one failure releases the stream's halves and ${fallback ? 'receives them again, kept off until a new call' : 'says it failed, kept nowhere'}`, () => {
    const done = []
    const failures = createNativeStreamFailures({
      fallback,
      release: (id) => done.push(['release', id]),
      receive: (id) => done.push(['receive', id]),
      showFailed: (id) => done.push(['failed', id]),
      partnerOf: (id) => (id === '9:6' ? ['9:7'] : []),
      keyOf: (id) => (id === '9:8' ? '9:8' : 'k'),
      log: quiet
    })
    failures.failed('9:6', 'decoder')
    const then = fallback ? 'receive' : 'failed'
    assert.deepEqual(done, [
      ['release', '9:6'],
      ['release', '9:7'],
      [then, '9:6'],
      [then, '9:7']
    ])
    assert.equal(failures.keptOff('k'), fallback)
    assert.equal(failures.keptOff('9:8'), false, 'the other streams stay native')

    done.length = 0
    failures.callGone(['9:6', '9:8', '9:8'], 'engine-exited')
    assert.deepEqual(done, [
      ['release', '9:6'],
      ['release', '9:8'],
      [then, '9:6'],
      [then, '9:8']
    ])
    done.length = 0
    failures.callGone([], 'engine-exited')
    assert.deepEqual(done, [])
    failures.reset()
    assert.equal(failures.keptOff('k'), false)
  })
}

test('the harness override starts off, only true sets it, and picturePath does not read it', () => {
  assert.equal(harnessKeepsReceiveOnChromium(), false)
  setHarnessReceiveOnChromium(true)
  assert.equal(harnessKeepsReceiveOnChromium(), true)
  // The call's choice of path reads it where it is made (soup/index.js), not here.
  assert.equal(picturePath(share('H264'), FULL), 'native')
  setHarnessReceiveOnChromium('yes')
  assert.equal(harnessKeepsReceiveOnChromium(), false, 'only true sets it')
  setHarnessReceiveOnChromium(true)
  setHarnessReceiveOnChromium(false)
  assert.equal(harnessKeepsReceiveOnChromium(), false)
})

test('a stream that failed or went with the process is said to have fallen back until a new call', () => {
  const failures = createNativeStreamFailures({
    release: () => {},
    receive: () => {},
    showFailed: () => {},
    keyOf: (id) => (id === '9:6' ? 'k' : id),
    log: quiet
  })
  assert.equal(failures.fellBack('k'), false)
  failures.failed('9:6', 'decoder')
  assert.equal(failures.fellBack('k'), true)
  assert.equal(failures.fellBack('9:8'), false, 'the other streams stay native')
  failures.callGone(['9:8'], 'engine-exited')
  assert.equal(failures.fellBack('9:8'), true)
  assert.equal(failures.keptOff('9:8'), false, 'a stream that went with the process may try again')
  assert.equal(failures.fellBack(null), false)
  failures.reset()
  assert.equal(failures.fellBack('k'), false)
  assert.equal(failures.fellBack('9:8'), false)
})

test('with the fallback off a failed stream is not said to have fallen back', () => {
  const failures = createNativeStreamFailures({
    fallback: false,
    release: () => {},
    receive: () => {},
    showFailed: () => {},
    keyOf: () => 'k',
    log: quiet
  })
  failures.failed('9:6', 'decoder')
  failures.callGone(['9:6'], 'engine-exited')
  assert.equal(failures.fellBack('k'), false)
})

// soup/index.js's last look before it registers a picture or a stream's sound whose sink it made
// natively: it lands there only if the controller does not keep its stream off and the stream did
// not fail since `before` (failuresOf, read before its path was asked).
const landsNatively = (failures, key, before) =>
  !failures.keptOff(key) && failures.failuresOf(key) === before

for (const fallback of [true, false]) {
  test(`fallback ${fallback ? 'on' : 'off'}: a share's sound still being made when its picture failed does not land natively`, () => {
    const done = []
    const failures = createNativeStreamFailures({
      fallback,
      release: (id) => done.push(['release', id]),
      receive: (id) => done.push(['receive', id]),
      showFailed: (id) => done.push(['failed', id]),
      // The sound 9:7 is pending: no entry, no tile, its sink on its way.
      partnerOf: (id) => (id === '9:6' ? ['9:7'] : []),
      keyOf: () => 'k',
      log: quiet
    })
    const before = failures.failuresOf('k')
    failures.failed('9:6', 'decoder')
    assert.equal(
      landsNatively(failures, 'k', before),
      false,
      "the sound would play natively beside its picture's failure"
    )
    // A watch after the failure: with the fallback on the stream stays with Chromium for the call,
    // with it off it tries natively again.
    const after = failures.failuresOf('k')
    assert.equal(landsNatively(failures, 'k', after), !fallback)
    // A stream that went with the process counts as failed too; a new call counts afresh.
    failures.callGone(['9:6'], 'engine-exited')
    assert.equal(failures.failuresOf('k'), after + 1)
    failures.reset()
    assert.equal(failures.failuresOf('k'), 0)
    assert.equal(landsNatively(failures, 'k', 0), true)
  })

  test(`fallback ${fallback ? 'on' : 'off'}: one source still being made when its call failed goes through callGone alone`, () => {
    const done = []
    const failures = createNativeStreamFailures({
      fallback,
      release: (id) => done.push(['release', id]),
      // soup's receive of a source still pending does nothing; the sink being made re-asks its
      // path itself.
      receive: (id) => done.push(['receive', id]),
      showFailed: (id) => done.push(['failed', id]),
      partnerOf: () => ['9:7'],
      keyOf: () => 'k',
      log: quiet
    })
    failures.callGone(['9:6'], 'source-closed-by-server')
    assert.deepEqual(done, [
      ['release', '9:6'],
      [fallback ? 'receive' : 'failed', '9:6']
    ])
    assert.equal(failures.keptOff('k'), false, 'a new call may try it natively again')
    assert.equal(failures.fellBack('k'), fallback)
    assert.equal(failures.reasonOf('k'), fallback ? 'source-closed-by-server' : null)
    assert.equal(failures.failuresOf('k'), 1)
  })
}

test('the reason a stream fell back is kept for the overlay until a new call', () => {
  const failures = createNativeStreamFailures({
    release: () => {},
    receive: () => {},
    showFailed: () => {},
    keyOf: (id) => (id === '9:6' ? 'k' : id),
    log: quiet
  })
  failures.failed('9:6', 'its pictures could not be imported')
  failures.callGone(['9:8'], 'engine-exited')
  assert.equal(failures.reasonOf('k'), 'its pictures could not be imported')
  assert.equal(failures.reasonOf('9:8'), 'engine-exited')
  failures.reset()
  assert.equal(failures.reasonOf('k'), null)
})
