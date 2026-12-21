// The native call's pictures as MediaStreams (nativeVideo.js), against a stand-in for the
// preload's frame channel and for MediaStreamTrackGenerator.
//   node --test src/renderer/src/lib/soup/nativeVideo.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { MAX_PENDING_WRITES, createNativeVideo } from './nativeVideo.js'

const quiet = { log() {}, warn() {} }

function frame() {
  return {
    closed: false,
    close() {
      this.closed = true
    }
  }
}

// A generator whose writes settle only when the test says so.
class Generator {
  constructor() {
    this.writes = []
    this.stopped = false
    this.writerClosed = false
    this.writable = {
      getWriter: () => ({
        write: (f) =>
          new Promise((resolve, reject) => {
            this.writes.push({ frame: f, resolve, reject })
          }),
        close: () => {
          this.writerClosed = true
          return Promise.resolve()
        }
      })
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

function rig({ now } = {}) {
  const opened = []
  let closes = 0
  const api = {
    open: (pid, onPicture, onClosed, onSinkFailed) => {
      const entry = { pid, onPicture, onClosed, onSinkFailed, resolve: null, reject: null }
      opened.push(entry)
      return new Promise((resolve, reject) => {
        entry.resolve = resolve
        entry.reject = reject
      })
    },
    close: () => closes++,
    stats: () => ({ held: 0 })
  }
  const video = createNativeVideo({
    bridge: () => api,
    Generator,
    Stream,
    log: quiet,
    ...(now ? { now } : {})
  })
  return { video, opened, closes: () => closes }
}

test("a sink's stream is made once and each of its pictures written to its generator", async () => {
  const { video, opened } = rig()
  const opening = video.open(10)
  opened[0].resolve()
  await opening
  const stream = video.stream(3)
  assert.equal(video.stream(3), stream)
  const generator = stream.tracks[0]
  const a = frame()
  opened[0].onPicture(a, { sink: 3, frame: 1, width: 1280, height: 720 })
  assert.equal(generator.writes[0].frame, a)
  generator.writes[0].resolve()
  await Promise.resolve()
  const row = video.stats().sinks[0]
  assert.equal(row.sink, 3)
  assert.equal(row.pictures, 1)
  assert.deepEqual(row.last, { sink: 3, frame: 1, width: 1280, height: 720 })
  assert.equal(video.stats().open, true)
})

test('a picture of a sink with no stream, or written in vain, is closed', async () => {
  const { video, opened } = rig()
  const opening = video.open(10)
  opened[0].resolve()
  await opening
  const lost = frame()
  opened[0].onPicture(lost, { sink: 99, frame: 1 })
  assert.equal(lost.closed, true)
  assert.equal(video.stats().noSink, 1)
  const generator = video.stream(4).tracks[0]
  const refused = frame()
  opened[0].onPicture(refused, { sink: 4, frame: 2 })
  generator.writes[0].reject(new Error('the track ended'))
  await new Promise((resolve) => setTimeout(resolve, 0))
  assert.equal(refused.closed, true)
  assert.equal(video.stats().sinks[0].writeErrors, 1)
})

test('a generator that takes nothing holds at most a few pictures; the rest are closed', () => {
  const { video, opened } = rig()
  void video.open(10)
  video.stream(5)
  const frames = Array.from({ length: MAX_PENDING_WRITES + 3 }, frame)
  for (const [i, f] of frames.entries()) opened[0].onPicture(f, { sink: 5, frame: i })
  assert.equal(frames.filter((f) => f.closed).length, 3)
  assert.equal(video.stats().sinks[0].dropped, 3)
})

test('the same process opens once; another closes the first, its sinks with it', async () => {
  const { video, opened, closes } = rig()
  const first = video.open(10)
  assert.equal(video.open(10), first)
  assert.equal(opened.length, 1)
  const generator = video.stream(1).tracks[0]
  const second = video.open(11)
  assert.equal(closes(), 1)
  assert.equal(generator.stopped, true)
  assert.equal(opened.length, 2)
  assert.equal(opened[1].pid, 11)
  opened[1].resolve()
  await second
  assert.equal(video.stats().pid, 11)
})

test("the channel's end ends every sink's track and is told to the listeners", async () => {
  const { video, opened } = rig()
  const opening = video.open(10)
  opened[0].resolve()
  await opening
  const generators = [video.stream(1).tracks[0], video.stream(2).tracks[0]]
  const heard = []
  video.onClosed((reason) => heard.push(reason))
  opened[0].onClosed('closed')
  assert.deepEqual(heard, ['closed'])
  assert.ok(generators.every((g) => g.stopped && g.writerClosed))
  assert.equal(video.stats().sinks.length, 0)
  assert.equal(video.stats().pid, null)
  // A late picture of a sink that went is closed.
  const late = frame()
  opened[0].onPicture(late, { sink: 1, frame: 9 })
  assert.equal(late.closed, true)
})

test("removing a sink ends its track; an open that fails leaves no channel", async () => {
  const { video, opened } = rig()
  const opening = video.open(10)
  const generator = video.stream(6).tracks[0]
  video.removeSink(6)
  assert.equal(generator.stopped, true)
  assert.equal(video.stats().sinks.length, 0)
  opened[0].reject(new Error('timed out'))
  await assert.rejects(opening, /timed out/)
  assert.equal(video.stats().pid, null)
  const none = createNativeVideo({ bridge: () => null, Generator, Stream, log: quiet })
  await assert.rejects(none.open(10), /no frame channel/)
})

const tick = () => new Promise((resolve) => setTimeout(resolve, 0))

// What the sink-failure listeners hear: [sink, reason] for each.
function sinkFailures(video) {
  const heard = []
  video.onSinkFailed((sink, reason) => heard.push([sink, reason]))
  return heard
}

test('a sink whose pictures cannot be written for a second is told once to the sink-failure listeners', async () => {
  let t = 0
  const { video, opened } = rig({ now: () => t })
  const opening = video.open(10)
  opened[0].resolve()
  await opening
  const heard = sinkFailures(video)
  const generator = video.stream(4).tracks[0]
  const writeAt = async (ms) => {
    t = ms
    opened[0].onPicture(frame(), { sink: 4, frame: ms })
    generator.writes.at(-1).reject(new Error('the track cannot take it'))
    await tick()
  }
  for (let ms = 0; ms < 1000; ms += 250) await writeAt(ms)
  assert.deepEqual(heard, [], 'under a second of failed writes is no failure yet')
  await writeAt(1000)
  await writeAt(1250)
  assert.equal(heard.length, 1)
  assert.equal(heard[0][0], 4)
  assert.equal(typeof heard[0][1], 'string')
})

test("a sink the window's end could not show is told to the sink-failure listeners", async () => {
  const { video, opened } = rig()
  const opening = video.open(10)
  opened[0].resolve()
  await opening
  const heard = sinkFailures(video)
  video.stream(3)
  // The preload's word that sink 3's pictures could not be imported for a second.
  opened[0].onSinkFailed(3, 'its pictures could not be imported')
  assert.deepEqual(heard, [[3, 'its pictures could not be imported']])
})

test('a sink made after its channel ended, then a reopen: no track ends without its sink being told failed', async () => {
  const { video, opened } = rig()
  const opening = video.open(10)
  opened[0].resolve()
  await opening
  const heard = sinkFailures(video)
  opened[0].onClosed('closed')
  // A sink whose add_video_sink was in flight when the channel ended lands now.
  const generator = video.stream(57)?.tracks[0] ?? null
  await tick()
  // Another stream asks for the channel again.
  void video.open(10)
  await tick()
  assert.ok(
    heard.some(([sink]) => sink === 57),
    `sink 57 was made on an ended channel${generator?.stopped ? ', the reopen ended its track,' : ''} and nobody was told it failed`
  )
})

test('a channel that never connected is not told to the closed listeners: its open rejects', async () => {
  const { video, opened } = rig()
  const ends = []
  video.onClosed((reason) => ends.push(reason))
  const opening = video.open(10)
  // As the preload does on a timeout: the channel's end, then the open's rejection.
  opened[0].onClosed('timed out')
  opened[0].reject(new Error('the frame channel timed out before the voice process connected'))
  await assert.rejects(opening, /timed out/)
  assert.deepEqual(ends, [])
})

test('a written picture between failed writes starts the second over: no failure', async () => {
  let t = 0
  const { video, opened } = rig({ now: () => t })
  const opening = video.open(10)
  opened[0].resolve()
  await opening
  const heard = sinkFailures(video)
  const generator = video.stream(4).tracks[0]
  const writeAt = async (ms, ok) => {
    t = ms
    opened[0].onPicture(frame(), { sink: 4, frame: ms })
    const write = generator.writes.at(-1)
    if (ok) write.resolve()
    else write.reject(new Error('the track cannot take it'))
    await tick()
  }
  await writeAt(0, false)
  await writeAt(600, true)
  await writeAt(700, false)
  await writeAt(1500, false)
  assert.deepEqual(heard, [])
})

test('a sink made after its channel ended is told failed even when a reopen ends it at once', async () => {
  const { video, opened } = rig()
  const opening = video.open(10)
  opened[0].resolve()
  await opening
  const heard = sinkFailures(video)
  opened[0].onClosed('closed')
  const generator = video.stream(57).tracks[0]
  void video.open(10)
  assert.equal(generator.stopped, true)
  await tick()
  assert.deepEqual(heard, [[57, 'the frame channel had ended']])
})

test("the preload's word that this window cannot show native pictures reaches the listeners with the sink, and the window keeps it after its channel closes", async () => {
  const { video, opened } = rig()
  assert.equal(video.notShown(), null)
  const opening = video.open(10)
  opened[0].resolve()
  await opening
  const heard = []
  video.onSinkFailed((sink, reason, windowReason) => heard.push([sink, reason, windowReason]))
  video.stream(3)
  opened[0].onSinkFailed(
    3,
    'its pictures cannot be shown in this window',
    'this window cannot show native pictures'
  )
  assert.deepEqual(heard, [
    [3, 'its pictures cannot be shown in this window', 'this window cannot show native pictures']
  ])
  assert.equal(video.notShown(), 'this window cannot show native pictures')
  video.close()
  assert.equal(video.notShown(), 'this window cannot show native pictures')
  // A sink failure without the window's word leaves the window as it was.
  const other = rig()
  const again = other.video.open(10)
  other.opened[0].resolve()
  await again
  other.video.stream(4)
  other.opened[0].onSinkFailed(4, 'its pictures could not be imported')
  assert.equal(other.video.notShown(), null)
})
