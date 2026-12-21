// The window's end of the frame channel (nativeVideo.js), against a stand-in frame bridge and a
// stand-in for Electron's sharedTexture.
//   node --test src/preload/nativeVideo.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  PICTURES_NOT_SHOWN,
  WINDOW_CANNOT_SHOW,
  createNativeVideoBridge,
  textureInfo
} from './nativeVideo.js'

const PID = 4242
const NAME = `pylon-frames-${'ab'.repeat(16)}`

const picture = (frame, extra = {}) => ({
  sink: 7,
  frame,
  width: 1920,
  height: 1088,
  visible: { x: 0, y: 0, width: 1920, height: 1080 },
  format: 'nv12',
  color_space: { primaries: 1, transfer: 1, matrix: 1, full_range: false },
  timestamp_us: 1000 + frame,
  handle: {
    modifier: '0x0000000000000000',
    planes: [
      { offset: 0, stride: 2048, size: 2228224 },
      { offset: 2228224, stride: 2048, size: 1114112 }
    ]
  },
  ...extra
})

function rig({
  bridgePath = '/x/frame-bridge.node',
  told = true,
  importFails = false,
  frameFails = false,
  read = () => Promise.resolve([]),
  readDeadlineMs = undefined,
  now = undefined
} = {}) {
  const calls = { invoke: [], loaded: [], closedFds: [], released: [], imports: [], closed: 0 }
  let channel = null
  const addon = {
    openChannel(pid, onPicture, onState) {
      channel = { pid, onPicture, onState, name: NAME }
      return {
        name: NAME,
        release: (frames) => {
          calls.released.push(...frames)
          return true
        },
        closeFds: (fds) => calls.closedFds.push(...fds),
        close: () => calls.closed++
      }
    }
  }
  const imports = []
  // Every copy the window made of a picture to read it back.
  const copies = []
  const frameOf = () => ({
    closed: false,
    close() {
      this.closed = true
    },
    clone() {
      const copy = {
        closed: false,
        close() {
          this.closed = true
        },
        allocationSize: () => 24,
        copyTo(buffer) {
          copy.reads = (copy.reads ?? 0) + 1
          copy.buffer = buffer
          return read(copies.indexOf(copy))
        }
      }
      copies.push(copy)
      return copy
    }
  })
  const sharedTexture = {
    subtle: {
      importSharedTexture(info) {
        const fails = typeof importFails === 'function' ? importFails(info) : importFails
        if (fails) throw new Error('could not create backing')
        const imported = {
          info,
          frame: frameOf(),
          releaseCallback: null,
          released: false,
          getVideoFrame() {
            if (frameFails) throw new Error('no frame for this texture')
            return this.frame
          },
          release(cb) {
            this.released = true
            this.releaseCallback = cb ?? null
          }
        }
        imports.push(imported)
        calls.imports.push(info)
        return imported
      }
    }
  }
  const bridge = createNativeVideoBridge({
    invoke: async (name, ...args) => {
      calls.invoke.push([name, ...args])
      if (name === 'nativevideo:bridge') return bridgePath
      if (name === 'nativevideo:connect') return told
      return null
    },
    sharedTexture,
    load: (path) => {
      calls.loaded.push(path)
      return addon
    },
    log: { log() {}, warn() {} },
    connectTimeoutMs: 200,
    ...(readDeadlineMs ? { readDeadlineMs } : {}),
    ...(now ? { now } : {})
  })
  return {
    bridge,
    calls,
    imports,
    copies,
    channel: () => channel,
    deliver: (p, fds = [31, 32]) => channel.onPicture({ message: JSON.stringify({ picture: p }), fds })
  }
}

test('the texture is described with the visible extent as its coded size and the real planes', () => {
  const info = textureInfo(picture(3), [11, 12])
  assert.deepEqual(info.codedSize, { width: 1920, height: 1080 })
  assert.deepEqual(info.visibleRect, { x: 0, y: 0, width: 1920, height: 1080 })
  assert.equal(info.pixelFormat, 'nv12')
  assert.equal(info.timestamp, 1003)
  assert.deepEqual(info.colorSpace, { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', range: 'limited' })
  assert.equal(info.handle.nativePixmap.modifier, '0')
  assert.deepEqual(info.handle.nativePixmap.planes, [
    { stride: 2048, offset: 0, size: 2228224, fd: 11 },
    { stride: 2048, offset: 2228224, size: 1114112, fd: 12 }
  ])
  // A modifier beyond 2^53 survives as a decimal string; unspecified colour is BT.709.
  const tiled = textureInfo(
    picture(3, {
      handle: { modifier: '0x0200000028a01f04', planes: [] },
      color_space: { primaries: 2, transfer: 2, matrix: 6, full_range: true }
    }),
    []
  )
  assert.equal(tiled.handle.nativePixmap.modifier, BigInt('0x0200000028a01f04').toString())
  assert.deepEqual(tiled.colorSpace, { primaries: 'bt709', transfer: 'bt709', matrix: 'smpte170m', range: 'full' })
})

test('open listens for the voice process, has main tell it the name, and resolves once it connected', async () => {
  const r = rig()
  const opening = r.bridge.open(PID, () => {}, () => {})
  await new Promise((resolve) => setTimeout(resolve, 0))
  assert.equal(r.channel().pid, PID)
  assert.deepEqual(r.calls.invoke, [['nativevideo:bridge'], ['nativevideo:connect', PID, NAME]])
  assert.deepEqual(r.calls.loaded, ['/x/frame-bridge.node'])
  r.channel().onState('connected')
  await opening
  assert.equal(r.bridge.stats().open, true)
})

test('a picture is imported, its descriptors closed, handed to the page, and released when Electron says so', async () => {
  const r = rig()
  const got = []
  const opening = r.bridge.open(PID, (frame, info) => got.push({ frame, info }), () => {})
  await new Promise((resolve) => setTimeout(resolve, 0))
  r.channel().onState('connected')
  await opening
  r.deliver(picture(5, { test: { pattern_frame: 9 } }), [41, 42])
  assert.deepEqual(r.calls.closedFds, [41, 42])
  assert.equal(got.length, 1)
  assert.equal(got[0].frame, r.imports[0].frame)
  assert.deepEqual(got[0].info, { sink: 7, frame: 5, width: 1920, height: 1080, timestamp_us: 1005, test: { pattern_frame: 9 } })
  // Not released while the frame is in use: only when Electron's callback comes.
  assert.equal(r.imports[0].released, true)
  assert.deepEqual(r.calls.released, [])
  r.imports[0].releaseCallback()
  assert.deepEqual(r.calls.released, [5])
  assert.equal(r.bridge.stats().held, 0)
})

test('a picture that cannot be imported is released at once and its descriptors closed', async () => {
  const r = rig({ importFails: true })
  const got = []
  const opening = r.bridge.open(PID, (frame) => got.push(frame), () => {})
  await new Promise((resolve) => setTimeout(resolve, 0))
  r.channel().onState('connected')
  await opening
  r.deliver(picture(6), [51, 52])
  assert.deepEqual(r.calls.closedFds, [51, 52])
  assert.deepEqual(r.calls.released, [6])
  assert.equal(got.length, 0)
  assert.equal(r.bridge.stats().importErrors, 1)
})

test('main not telling the process, no connection in time, or no bridge: open rejects with nothing left open', async () => {
  const refused = rig({ told: false })
  await assert.rejects(refused.bridge.open(PID, () => {}, () => {}), /was not told/)
  assert.equal(refused.calls.closed, 1)
  assert.equal(refused.bridge.stats().open, false)

  const silent = rig()
  await assert.rejects(silent.bridge.open(PID, () => {}, () => {}), /timed out/)
  assert.equal(silent.calls.closed, 1)

  const none = rig({ bridgePath: null })
  await assert.rejects(none.bridge.open(PID, () => {}, () => {}), /no frame bridge/)
})

test('when the context goes the channel is closed untold, and the bridge is not called after', async () => {
  const r = rig()
  const ends = []
  const opening = r.bridge.open(
    PID,
    () => {},
    (reason) => ends.push(reason)
  )
  await new Promise((resolve) => setTimeout(resolve, 0))
  r.channel().onState('connected')
  await opening
  r.deliver(picture(5), [41, 42])
  r.bridge.contextGone()
  assert.equal(r.calls.closed, 1)
  assert.deepEqual(ends, [])
  // Electron's release callback of a texture the page held, after the context went.
  r.imports[0].releaseCallback()
  assert.deepEqual(r.calls.released, [])
  // A message the bridge dropped at the end comes as null; nothing is called for it.
  r.channel().onPicture(null)
  assert.deepEqual(r.calls.closedFds, [41, 42])
  r.bridge.contextGone()
  assert.equal(r.calls.closed, 1)
  await assert.rejects(
    r.bridge.open(
      PID,
      () => {},
      () => {}
    ),
    /the window is going/
  )
  assert.equal(r.calls.loaded.length, 1)
})

test('the end of the channel is told once; a channel the page closed tells nothing', async () => {
  const r = rig()
  const ends = []
  const opening = r.bridge.open(PID, () => {}, (reason) => ends.push(reason))
  await new Promise((resolve) => setTimeout(resolve, 0))
  r.channel().onState('connected')
  await opening
  r.channel().onState('refused 77')
  assert.equal(r.bridge.stats().refusedPeers, 1)
  assert.deepEqual(ends, [])
  r.channel().onState('closed')
  r.channel().onState('closed')
  assert.deepEqual(ends, ['closed'])
  // A picture still queued for the ended channel goes straight back.
  r.deliver(picture(8), [61, 62])
  assert.deepEqual(r.calls.released, [8])
  assert.deepEqual(r.calls.closedFds, [61, 62])

  const own = rig()
  const ownEnds = []
  const ownOpening = own.bridge.open(PID, () => {}, (reason) => ownEnds.push(reason))
  await new Promise((resolve) => setTimeout(resolve, 0))
  own.channel().onState('connected')
  await ownOpening
  own.bridge.close()
  own.channel().onState('closed')
  assert.deepEqual(ownEnds, [])
  assert.equal(own.calls.closed, 1)
})

// Opens a connected channel with a clock the test moves, and gathers what the page is told of
// a sink whose pictures the window cannot show.
async function failingChannel(options) {
  let t = 0
  const r = rig({ ...options, now: () => t })
  const failed = []
  const opening = r.bridge.open(
    PID,
    () => {},
    () => {},
    (sink, reason) => failed.push([sink, reason])
  )
  await new Promise((resolve) => setTimeout(resolve, 0))
  r.channel().onState('connected')
  await opening
  return { r, failed, at: (ms) => (t = ms) }
}

for (const [what, options, cause] of [
  ['imported', { importFails: true }, /import/],
  ['given a frame', { frameFails: true }, /frame/]
]) {
  test(`pictures of a sink that cannot be ${what} for a second are told to the page once, as that sink's failure`, async () => {
    const { r, failed, at } = await failingChannel(options)
    for (let ms = 0; ms < 1000; ms += 250) {
      at(ms)
      r.deliver(picture(ms, { sink: 7 }), [41, 42])
    }
    assert.deepEqual(failed, [], 'under a second of failed pictures is no failure yet')
    at(1000)
    r.deliver(picture(1000, { sink: 7 }), [41, 42])
    at(1250)
    r.deliver(picture(1250, { sink: 7 }), [41, 42])
    assert.equal(failed.length, 1)
    assert.equal(failed[0][0], 7)
    assert.match(failed[0][1], cause)
    // Every picture still went straight back.
    assert.equal(r.calls.released.length, 6)
  })
}

test('one picture that cannot be imported among good ones is no failure', async () => {
  let bad = true
  const { r, failed, at } = await failingChannel({ importFails: () => bad })
  at(0)
  r.deliver(picture(1, { sink: 7 }), [41, 42])
  bad = false
  at(500)
  r.deliver(picture(2, { sink: 7 }), [41, 42])
  // The picture is shown once its read came back.
  await new Promise((resolve) => setTimeout(resolve, 0))
  bad = true
  at(1100)
  r.deliver(picture(3, { sink: 7 }), [41, 42])
  assert.deepEqual(failed, [])
})

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

// Opens a connected channel with a clock the test moves; gathers the sink failures told to the
// page with the window's word, if any.
async function readingChannel(options) {
  let t = 0
  const r = rig({ ...options, now: () => t })
  const failed = []
  const got = []
  const opening = r.bridge.open(
    PID,
    (frame) => got.push(frame),
    () => {},
    (sink, reason, windowReason) => failed.push([sink, reason, windowReason])
  )
  await settle()
  r.channel().onState('connected')
  await opening
  return { r, failed, got, at: (ms) => (t = ms) }
}

const unreadable = () => Promise.reject(new Error('Failed to read VideoFrame data.'))

test('a sink whose pictures are imported but cannot be read back for a second has failed once, the window with it, and main hears it once', async () => {
  const { r, failed, got, at } = await readingChannel({ read: unreadable })
  for (let ms = 0; ms < 1000; ms += 250) {
    at(ms)
    r.deliver(picture(ms, { sink: 7 }), [41, 42])
    await settle()
  }
  assert.deepEqual(failed, [], 'under a second of unreadable pictures is no failure yet')
  at(1000)
  r.deliver(picture(1000, { sink: 7 }), [41, 42])
  await settle()
  at(1250)
  r.deliver(picture(1250, { sink: 7 }), [41, 42])
  await settle()
  assert.deepEqual(failed, [[7, PICTURES_NOT_SHOWN, WINDOW_CANNOT_SHOW]])
  // A second sink of the same window fails by its own reads, and main is not told again.
  for (let ms = 1500; ms <= 2500; ms += 250) {
    at(ms)
    r.deliver(picture(ms, { sink: 8 }), [41, 42])
    await settle()
  }
  assert.deepEqual(failed.at(-1), [8, PICTURES_NOT_SHOWN, WINDOW_CANNOT_SHOW])
  assert.equal(failed.length, 2)
  assert.deepEqual(
    r.calls.invoke.filter(([name]) => name === 'nativevideo:not-shown'),
    [['nativevideo:not-shown', WINDOW_CANNOT_SHOW]]
  )
  // Each picture still went to the page; every copy made to read one was closed.
  assert.equal(got.length, 11)
  assert.ok(r.copies.length > 0)
  assert.ok(r.copies.every((copy) => copy.closed))
  assert.equal(r.bridge.stats().readErrors, r.copies.length)
})

test('a sink whose first read comes back is verified and never read again, and another sink is read for itself', async () => {
  let fails = false
  const { r, failed } = await readingChannel({
    read: () => (fails ? unreadable() : Promise.resolve([]))
  })
  r.deliver(picture(1, { sink: 7 }), [41, 42])
  await settle()
  fails = true
  for (let i = 2; i <= 6; i++) {
    r.deliver(picture(i, { sink: 7 }), [41, 42])
    await settle()
  }
  assert.equal(r.copies.length, 1, 'one read for the sink')
  assert.equal(r.copies[0].closed, true)
  assert.ok(r.copies[0].buffer.byteLength >= 24, 'the read takes the whole picture')
  r.deliver(picture(7, { sink: 8 }), [41, 42])
  await settle()
  assert.equal(r.copies.length, 2, 'the other sink is read for itself')
  assert.deepEqual(failed, [])
})

test('one read at a time per sink: the pictures meanwhile count neither way, a read that never comes back fails nothing', async () => {
  let finish
  const { r, failed, at } = await readingChannel({
    read: () => new Promise((resolve) => (finish = resolve)),
    readDeadlineMs: 60_000
  })
  for (let ms = 0; ms <= 3000; ms += 250) {
    at(ms)
    r.deliver(picture(ms, { sink: 7 }), [41, 42])
    await settle()
  }
  assert.equal(r.copies.length, 1, 'no second read while the first is out')
  assert.deepEqual(failed, [])
  finish([])
  await settle()
  r.deliver(picture(3250, { sink: 7 }), [41, 42])
  await settle()
  assert.equal(r.copies.length, 1)
  assert.equal(r.copies[0].closed, true)
  assert.deepEqual(failed, [])
})

test('a read still out at its deadline is given up: its copy is closed, it counts neither way, and the next picture is read', async () => {
  const { r, failed, at } = await readingChannel({
    read: () => new Promise(() => {}),
    readDeadlineMs: 20
  })
  at(0)
  r.deliver(picture(1, { sink: 7 }), [41, 42])
  await new Promise((resolve) => setTimeout(resolve, 50))
  assert.equal(r.copies[0].closed, true)
  at(5000)
  r.deliver(picture(2, { sink: 7 }), [41, 42])
  await settle()
  assert.equal(r.copies.length, 2)
  assert.deepEqual(failed, [])
})

test('an unreadable picture between readable ones is no failure', async () => {
  let fails = true
  const { r, failed, at } = await readingChannel({
    read: () => (fails ? unreadable() : Promise.resolve([]))
  })
  at(0)
  r.deliver(picture(1, { sink: 7 }), [41, 42])
  await settle()
  fails = false
  at(500)
  r.deliver(picture(2, { sink: 7 }), [41, 42])
  await settle()
  fails = true
  at(1100)
  r.deliver(picture(3, { sink: 7 }), [41, 42])
  await settle()
  assert.deepEqual(failed, [])
})
