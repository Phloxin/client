// A native screen share's sound from its sidecar: what is asked for, and the StreamAudio
// source's life beside the video.
//   node --test src/renderer/src/lib/soup/nativeShareAudio.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  createNativeAudioProducer,
  createNativeShareAudio,
  nativeShareAudioRequest
} from './nativeShareAudio.js'

const RTP = { mid: 'a0', codecs: [{ mimeType: 'audio/opus', payloadType: 111 }] }
const KEY = '1:7:abc'
const quiet = { warn: () => {}, log: () => {} }

// The share's transport as soup/index.js gives it: what was asked of it, and sources that are
// on the node.
function fakeAux({ fail = null, hold = false } = {}) {
  let next = 40
  let release = null
  const aux = {
    created: [],
    closed: [],
    createAudioSource: async (rtpParameters, streamKey) => {
      aux.created.push({ rtpParameters, streamKey })
      if (hold) await new Promise((resolve) => (release = resolve))
      if (fail) throw fail
      return String(next++)
    },
    closeSource: (id) => aux.closed.push(id),
    release: () => release?.()
  }
  return aux
}

function share({ request = { mode: 'system' }, aux = fakeAux(), stats = () => null } = {}) {
  const ended = []
  const sound = createNativeShareAudio({
    request,
    aux,
    streamKey: KEY,
    stats,
    onEnded: (message) => ended.push(message),
    log: quiet
  })
  return { sound, aux, ended }
}

const active = () => true
const stopped = () => false

// ─── What is asked for ───────────────────────────────────────────

test('the picker modes the sidecar captures are asked for as they are', () => {
  assert.deepEqual(nativeShareAudioRequest({ audioMode: 'system' }), { mode: 'system' })
  assert.deepEqual(nativeShareAudioRequest({ audioMode: 'system-exclude-self' }), {
    mode: 'system-exclude-self'
  })
  assert.deepEqual(nativeShareAudioRequest({ audioMode: 'app', audioTargets: ['window:13:0'] }), {
    mode: 'app',
    targets: ['window:13:0']
  })
  assert.deepEqual(nativeShareAudioRequest({ audioMode: 'app', audioTargets: ['4210', 4388] }), {
    mode: 'app',
    targets: ['4210', '4388']
  })
})

test('no sound, Chromium loopback, or app without targets asks the sidecar for nothing', () => {
  for (const fields of [
    { audioMode: 'none' },
    { audioMode: 'system-legacy' },
    { audioMode: undefined },
    { audioMode: 'app' },
    { audioMode: 'app', audioTargets: [] },
    { audioMode: 'app', audioTargets: [null] },
    {}
  ]) {
    assert.equal(nativeShareAudioRequest(fields), null, JSON.stringify(fields))
  }
  assert.equal(nativeShareAudioRequest(), null)
})

test("the harness's test tone is asked for whatever the picker chose", () => {
  for (const audioMode of ['none', 'system-legacy', 'system', 'app']) {
    assert.deepEqual(
      nativeShareAudioRequest({ audioMode, audioTargets: ['1'], testAudio: 'tone' }),
      { mode: 'tone' },
      audioMode
    )
  }
  assert.deepEqual(nativeShareAudioRequest({ audioMode: 'system', testAudio: 'other' }), {
    mode: 'system'
  })
})

// ─── The producer-like object ────────────────────────────────────

test('the sound source is a producer of its stream that pauses by a flag only', async () => {
  let stats = null
  const producer = createNativeAudioProducer({
    id: '41',
    rtpParameters: RTP,
    streamKey: KEY,
    stats: () => stats
  })
  assert.equal(producer.native, true)
  assert.equal(producer.id, '41')
  assert.equal(producer.kind, 'audio')
  assert.equal(producer.rtpParameters, RTP)
  assert.deepEqual(producer.appData, { produced: 'ScreenShareAudio', streamKey: KEY })
  assert.equal(producer.rtpSender, null)
  assert.equal((await producer.getStats()).size, 0)
  assert.equal(producer.paused, false)
  producer.pause()
  assert.equal(producer.paused, true)
  producer.resume()
  assert.equal(producer.paused, false)
  // The engine's statistics: the sound's part.
  assert.equal(producer.debugStats, null)
  stats = { frames_sent: 9, audio: { frames_sent: 50 } }
  assert.deepEqual(producer.debugStats, { frames_sent: 50 })
  stats = { frames_sent: 9 }
  assert.equal(producer.debugStats, null)
  stats = { audio: { frames_sent: 51 } }
  assert.equal(producer.closed, false)
  producer.close()
  assert.equal(producer.closed, true)
  assert.equal(producer.debugStats, null)
})

// ─── Its life beside the video ───────────────────────────────────

test('sound from the sidecar: its source is made before the start, and is the producer', async () => {
  const { sound, aux } = share()
  sound.opened({ rtp_parameters: {}, audio_rtp_parameters: RTP })
  assert.equal(sound.onSidecar, true)
  assert.equal(sound.producer, null)
  assert.equal(await sound.createSource(active), '40')
  assert.deepEqual(aux.created, [{ rtpParameters: RTP, streamKey: KEY }])
  sound.goLive()
  assert.equal(sound.producer.id, '40')
  assert.equal(sound.producer.rtpParameters, RTP)
  assert.equal(sound.error, null)
  assert.deepEqual(aux.closed, [])
})

test('no sound asked for: the sidecar is asked nothing and nothing is made', async () => {
  const { sound, aux } = share({ request: null })
  sound.opened({ audio_rtp_parameters: RTP })
  assert.equal(sound.onSidecar, false)
  assert.equal(await sound.createSource(active), null)
  assert.deepEqual(aux.created, [])
  assert.equal(sound.producer, null)
  // An audio_error for a share without sound is nobody's.
  sound.goLive()
  sound.ended('stray')
  assert.equal(sound.error, null)
})

test('a sidecar that captures no sound answers with neither field: the sound is not its', async () => {
  const { sound, aux } = share()
  sound.opened({ rtp_parameters: {} })
  assert.equal(sound.onSidecar, false)
  assert.equal(sound.error, null)
  assert.equal(await sound.createSource(active), null)
  assert.deepEqual(aux.created, [])
})

test("opened's audio_error: no source, the share is video-only and is told once live", async () => {
  const { sound, aux, ended } = share()
  sound.opened({ audio_error: 'the router has no stereo Opus' })
  assert.equal(sound.onSidecar, true)
  assert.equal(sound.error, 'the router has no stereo Opus')
  assert.equal(await sound.createSource(active), null)
  assert.deepEqual(aux.created, [])
  sound.goLive()
  assert.equal(sound.producer, null)
  // An event after it changes nothing: told once, by the start.
  sound.ended('again')
  assert.equal(sound.error, 'the router has no stereo Opus')
  assert.deepEqual(ended, [])
})

test('audio_error mid-share: the source leaves the node, the share hears it once', async () => {
  const { sound, aux, ended } = share()
  sound.opened({ audio_rtp_parameters: RTP })
  await sound.createSource(active)
  sound.goLive()
  const producer = sound.producer
  sound.ended('target process exited')
  assert.deepEqual(aux.closed, ['40'])
  assert.equal(producer.closed, true)
  assert.equal(sound.producer, null)
  assert.deepEqual(ended, ['target process exited'])
  // Told by onEnded, so not again by the start.
  assert.equal(sound.error, null)
  sound.ended('target process exited')
  assert.deepEqual(ended, ['target process exited'])
  assert.deepEqual(aux.closed, ['40'])
  // A move to Chromium still takes the share's sound over.
  assert.equal(sound.onSidecar, true)
})

test('audio_error before the share is live: the source goes, the start tells of it', async () => {
  const { sound, aux, ended } = share()
  sound.opened({ audio_rtp_parameters: RTP })
  await sound.createSource(active)
  sound.ended('WASAPI activation timed out')
  assert.deepEqual(aux.closed, ['40'])
  sound.goLive()
  assert.equal(sound.producer, null)
  assert.equal(sound.error, 'WASAPI activation timed out')
  assert.deepEqual(ended, [])
})

test('audio_error before the source is made: none is made', async () => {
  const { sound, aux } = share()
  sound.opened({ audio_rtp_parameters: RTP })
  sound.ended('PipeWire unreachable')
  assert.equal(await sound.createSource(active), null)
  assert.deepEqual(aux.created, [])
  assert.equal(sound.error, 'PipeWire unreachable')
})

test('audio_error while the node makes the source: it is closed once made', async () => {
  const aux = fakeAux({ hold: true })
  const { sound } = share({ aux })
  sound.opened({ audio_rtp_parameters: RTP })
  const making = sound.createSource(active)
  sound.ended('target gone')
  aux.release()
  assert.equal(await making, null)
  assert.deepEqual(aux.closed, ['40'])
  assert.equal(sound.producer, null)
  assert.equal(sound.error, 'target gone')
})

test('a source the node refuses leaves the share video-only, not failed', async () => {
  const { sound } = share({ aux: fakeAux({ fail: new Error('CreateSource refused') }) })
  sound.opened({ audio_rtp_parameters: RTP })
  assert.equal(await sound.createSource(active), null)
  sound.goLive()
  assert.equal(sound.producer, null)
  assert.equal(sound.error, 'CreateSource refused')
  assert.equal(sound.onSidecar, true)
})

test('a share stopped while the source was made fails its start', async () => {
  const refused = share({ aux: fakeAux({ fail: new Error('media reset') }) })
  refused.sound.opened({ audio_rtp_parameters: RTP })
  await assert.rejects(refused.sound.createSource(stopped), /media reset/)

  const aux = fakeAux({ hold: true })
  const { sound } = share({ aux })
  sound.opened({ audio_rtp_parameters: RTP })
  const making = sound.createSource(stopped)
  sound.close({ ownSource: true })
  aux.release()
  await assert.rejects(making, /ended while its sound was created/)
  assert.deepEqual(aux.closed, ['40'])
})

test('a start that failed closes its own source; a live share leaves it to its owner', async () => {
  const failed = share()
  failed.sound.opened({ audio_rtp_parameters: RTP })
  await failed.sound.createSource(active)
  const ownProducer = failed.sound.producer
  failed.sound.close({ ownSource: true })
  assert.deepEqual(failed.aux.closed, ['40'])
  assert.equal(ownProducer.closed, true)

  const live = share()
  live.sound.opened({ audio_rtp_parameters: RTP })
  await live.sound.createSource(active)
  live.sound.goLive()
  const producer = live.sound.producer
  live.sound.close()
  // stopShareContext closes it on the node, after the share's transport close was sent.
  assert.deepEqual(live.aux.closed, [])
  assert.equal(producer.closed, true)
  assert.equal(live.sound.producer, null)
  // Nothing after the close.
  live.sound.ended('late')
  assert.deepEqual(live.ended, [])
  live.sound.close({ ownSource: true })
  assert.deepEqual(live.aux.closed, [])
})

test('the live source keeps its object and id, and reads the sound of the latest statistics', async () => {
  let stats = { audio: { packets_sent: 50 } }
  const { sound, aux } = share({ stats: () => stats })
  sound.opened({ audio_rtp_parameters: RTP })
  await sound.createSource(active)
  sound.goLive()
  const producer = sound.producer
  assert.deepEqual(producer.debugStats, { packets_sent: 50 })
  // Newer statistics, with the video's beside the sound's: the source reads only the sound's.
  stats = { codec: 'H264', audio: { packets_sent: 100 } }
  assert.equal(sound.producer, producer)
  assert.equal(sound.producer.id, '40')
  assert.deepEqual(sound.producer.debugStats, { packets_sent: 100 })
  assert.deepEqual(aux.created.length, 1)
})

test('testInfo says what was asked and what became of it, and nothing more', async () => {
  const { sound } = share({ stats: () => ({ audio: { frames_sent: 3 } }) })
  assert.deepEqual(sound.testInfo(), {
    asked: 'system',
    onSidecar: false,
    sourceId: null,
    paused: null,
    error: null,
    stats: null
  })
  sound.opened({ audio_rtp_parameters: RTP })
  await sound.createSource(active)
  assert.deepEqual(sound.testInfo(), {
    asked: 'system',
    onSidecar: true,
    sourceId: '40',
    paused: false,
    error: null,
    stats: { frames_sent: 3 }
  })
  sound.goLive()
  sound.ended('gone')
  assert.deepEqual(sound.testInfo(), {
    asked: 'system',
    onSidecar: true,
    sourceId: null,
    paused: null,
    error: 'gone',
    stats: null
  })
})
