// The native call's frame channel as the receive path asks for it (nativeFrames.js), over the real
// nativeVideo.js and the real failure controller, against a stand-in for the preload's channel.
//   node --test src/renderer/src/lib/soup/nativeFrames.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { FRAME_CHANNEL_DID_NOT_OPEN, createNativeFrames } from './nativeFrames.js'
import { createNativeStreamFailures } from './nativeStreams.js'
import { createNativeVideo } from './nativeVideo.js'

const quiet = { log() {}, warn() {} }
const tick = () => new Promise((resolve) => setTimeout(resolve, 0))

class Generator {
  constructor() {
    this.stopped = false
    this.writable = {
      getWriter: () => ({ write: () => Promise.resolve(), close: () => Promise.resolve() })
    }
  }
  stop() {
    this.stopped = true
  }
}

class Stream {
  constructor(tracks) {
    this.tracks = tracks
  }
}

// `connects`: whether the voice process connects to a channel; one that does not ends as the
// preload's does on its timeout (the channel's end told, then the open rejected).
function rig({ fallback, connects = true }) {
  const opens = []
  const api = {
    open: (pid, onPicture, onClosed, onSinkFailed) => {
      const entry = { pid, onClosed, onSinkFailed }
      opens.push(entry)
      if (connects) return Promise.resolve()
      onClosed('timed out')
      return Promise.reject(
        new Error('the frame channel timed out before the voice process connected')
      )
    },
    close: () => {},
    stats: () => ({})
  }
  const video = createNativeVideo({ bridge: () => api, Generator, Stream, log: quiet })
  const done = []
  const pictures = new Set()
  const failures = createNativeStreamFailures({
    fallback,
    release: (id) => {
      pictures.delete(id)
      done.push(['release', id])
    },
    receive: (id) => done.push(['receive', id]),
    showFailed: (id) => done.push(['failed', id]),
    keyOf: (id) => `key-${id}`,
    log: quiet
  })
  let call = { session: { pid: 10 } }
  const frames = createNativeFrames({
    video,
    currentCall: () => call,
    failures,
    nativePictures: () => [...pictures],
    log: quiet
  })
  return {
    video,
    frames,
    failures,
    opens,
    done,
    pictures,
    call: () => call,
    newCall: (pid = 11) => (call = { session: { pid } })
  }
}

for (const fallback of [true, false]) {
  const then = fallback ? 'receive' : 'failed'

  test(`fallback ${fallback ? 'on' : 'off'}: a frame channel that did not open is asked once per call; each picture of the call fails at once through the controller`, async () => {
    const r = rig({ fallback, connects: false })
    const first = r.call()
    assert.equal(await r.frames.framesFor(first), false)
    assert.equal(await r.frames.framesFor(first), false)
    assert.equal(r.opens.length, 1, 'the second stream does not wait on the channel again')
    assert.equal(r.frames.failStream('9:6'), fallback)
    assert.equal(r.frames.failStream('9:8'), fallback)
    assert.deepEqual(r.done, [
      ['release', '9:6'],
      [then, '9:6'],
      ['release', '9:8'],
      [then, '9:8']
    ])
    assert.equal(r.failures.reasonOf('key-9:6'), fallback ? FRAME_CHANNEL_DID_NOT_OPEN : null)
    assert.equal(r.failures.fellBack('key-9:8'), fallback)
    // A new call tries afresh.
    r.failures.reset()
    assert.equal(await r.frames.framesFor(r.newCall()), false)
    assert.equal(r.opens.length, 2)
  })

  test(`fallback ${fallback ? 'on' : 'off'}: a channel that ended after it opened fails every picture it carried, and the next ask opens a new one`, async () => {
    const r = rig({ fallback })
    assert.equal(await r.frames.framesFor(r.call()), true)
    r.pictures.add('9:6')
    r.pictures.add('9:8')
    r.opens[0].onClosed('closed')
    assert.deepEqual(r.done, [
      ['release', '9:6'],
      [then, '9:6'],
      ['release', '9:8'],
      [then, '9:8']
    ])
    assert.equal(r.failures.reasonOf('key-9:6'), fallback ? 'the frame channel closed' : null)
    assert.equal(await r.frames.framesFor(r.call()), true)
    assert.equal(r.opens.length, 2)
  })

  test(`fallback ${fallback ? 'on' : 'off'}: a picture whose sink lands on a channel that had ended is told failed, and a reopen ends no track untold`, async () => {
    const r = rig({ fallback })
    assert.equal(await r.frames.framesFor(r.call()), true)
    const told = []
    // soup/index.js's listener: the sink's picture fails through the controller.
    r.video.onSinkFailed((sink, reason) => {
      told.push(sink)
      r.failures.failed(`9:${sink}`, reason)
    })
    r.opens[0].onClosed('closed')
    const generator = r.video.stream(57).tracks[0]
    r.pictures.add('9:57')
    await tick()
    assert.deepEqual(told, [57])
    assert.deepEqual(r.done, [
      ['release', '9:57'],
      [then, '9:57']
    ])
    assert.equal(r.failures.reasonOf('key-9:57'), fallback ? 'the frame channel had ended' : null)
    assert.equal(await r.frames.framesFor(r.call()), true)
    assert.equal(generator.stopped, true)
    assert.deepEqual(told, [57], 'told once')
  })
}

test("the end of a channel of a call that is no longer the call's fails nothing", async () => {
  const r = rig({ fallback: true })
  assert.equal(await r.frames.framesFor(r.call()), true)
  r.pictures.add('9:6')
  r.newCall()
  r.opens[0].onClosed('closed')
  assert.deepEqual(r.done, [])
})

test('a call without a process has no channel; close forgets the call so the next ask opens again', async () => {
  const r = rig({ fallback: true })
  assert.equal(await r.frames.framesFor({ session: null }), false)
  assert.equal(r.opens.length, 0)
  assert.equal(await r.frames.framesFor(r.call()), true)
  r.frames.close()
  assert.equal(await r.frames.framesFor(r.call()), true)
  assert.equal(r.opens.length, 2)
})

for (const fallback of [true, false]) {
  const then = fallback ? 'receive' : 'failed'

  test(`fallback ${fallback ? 'on' : 'off'}: once the window is known not to show native pictures, every later picture of this and later calls fails at once through the controller, with no channel asked`, async () => {
    const r = rig({ fallback })
    assert.equal(await r.frames.framesFor(r.call()), true)
    r.video.stream(3)
    r.opens[0].onSinkFailed(
      3,
      'its pictures cannot be shown in this window',
      'this window cannot show native pictures'
    )
    assert.equal(await r.frames.framesFor(r.call()), false)
    assert.equal(r.frames.failStream('9:8'), fallback)
    assert.deepEqual(r.done, [
      ['release', '9:8'],
      [then, '9:8']
    ])
    assert.equal(
      r.failures.reasonOf('key-9:8'),
      fallback ? 'this window cannot show native pictures' : null
    )
    r.failures.reset()
    assert.equal(await r.frames.framesFor(r.newCall()), false)
    assert.equal(
      r.opens.length,
      1,
      'no channel is opened for a window that cannot show its pictures'
    )
  })
}
