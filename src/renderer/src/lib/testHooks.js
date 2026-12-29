// window.pylonTest, the e2e harness's handle (client/e2e). Installed only when the preload says
// the app was launched with PYLON_TEST=1. soup hands in its state through configureTestHooks.
import { setOsNotifyPrefs } from './osNotifications'
import { setSoundStateMap } from './sounds'
import { nativePreviewTally } from './soup/nativeShare'
import { setStreamPreviewBehind, streamPreviewBehind } from './soup/nativeStreamPreview'
import { harnessKeepsReceiveOnChromium, setHarnessReceiveOnChromium } from './soup/nativeStreams'
import { nativeStreamConsumerStats, nativeStreamSyncEntry } from './soup/nativeStreamRows'
import { nativeVideo } from './soup/nativeVideo'
import { harnessKeepsSendCodec, setHarnessKeepSendCodec } from './soup/senderCodecDowngrade'
import { nativeConsumerStats, nativeProducerStats, nativeSinkStats } from './soup/nativeVoiceStats'
import { frameJitterMs, interFrameSnapshot } from './streamStats'

let getRemoteConsumers = () => new Map()
let getConsumerTransport = () => null
let getProducers = () => []
let getShareContexts = () => []
let getAttenuation = () => null
// The native call (soup/index.js nativeVoiceView) or null, and which path carries the voice
// (voicePathView).
let getNativeVoice = () => null
let getVoicePath = () => null
let getChromiumOutput = () => null
let dropVoiceSocket = () => {}
// soup's callbacks of the session now (onVideoStream, onStreamEnded, ...).
let getCallbacks = () => ({})

export function configureTestHooks(dependencies = {}) {
  if (dependencies.getRemoteConsumers) getRemoteConsumers = dependencies.getRemoteConsumers
  if (dependencies.getConsumerTransport) getConsumerTransport = dependencies.getConsumerTransport
  if (dependencies.getProducers) getProducers = dependencies.getProducers
  if (dependencies.getShareContexts) getShareContexts = dependencies.getShareContexts
  if (dependencies.getAttenuation) getAttenuation = dependencies.getAttenuation
  if (dependencies.getNativeVoice) getNativeVoice = dependencies.getNativeVoice
  if (dependencies.getVoicePath) getVoicePath = dependencies.getVoicePath
  if (dependencies.getChromiumOutput) getChromiumOutput = dependencies.getChromiumOutput
  if (dependencies.dropVoiceSocket) dropVoiceSocket = dependencies.dropVoiceSocket
  if (dependencies.getCallbacks) getCallbacks = dependencies.getCallbacks
}

const ownerOf = (entry) => (entry.clientId == null ? null : String(entry.clientId))

// Every consumer, and each remote microphone the native call plays as one more (`native: true`,
// no consumer behind it). A picture or a stream's sound the native call receives is listed with
// the others, `native: true` too (its stand-in consumer holds the source and, for a picture, the
// track of its frame channel's MediaStream).
function consumers() {
  const list = [...getRemoteConsumers().values()].map((entry) => ({
    consumerId: entry.consumerId,
    kind: entry.kind,
    owner: ownerOf(entry),
    sourceKind: entry.consumer?.appData?.source?.kind ?? null,
    sinkNode: entry.sinkNode,
    ...(entry.native ? { native: true } : {})
  }))
  for (const sink of getNativeVoice()?.sinks ?? []) {
    list.push({
      consumerId: sink.consumerId,
      kind: 'audio',
      owner: ownerOf(sink),
      sourceKind: 'Microphone',
      sinkNode: sink.sinkNode,
      native: true
    })
  }
  return list
}

function localProducers() {
  const list = getProducers().filter((p) => !p.closed)
  for (const ctx of getShareContexts()) {
    for (const p of [ctx.producer, ctx.audioProducer]) {
      if (p && !p.closed && !list.includes(p)) list.push(p)
    }
  }
  return list
}

// Each consumer's inter-frame counters at the last rtcStats(): a sample's
// frameJitterMs is over the time since then, the first one over the consumer's life.
const interFrameBefore = new Map()
const NO_FRAMES = { totalInterFrameDelay: 0, totalSquaredInterFrameDelay: 0, framesDecoded: 0 }

async function consumerStats(entry) {
  const base = { consumerId: entry.consumerId, kind: entry.kind, owner: ownerOf(entry) }
  try {
    const report = await entry.consumer.getStats()
    for (const s of report.values()) {
      if (s.type !== 'inbound-rtp') continue
      const before = interFrameBefore.get(entry.consumerId) ?? NO_FRAMES
      interFrameBefore.set(entry.consumerId, interFrameSnapshot(s))
      return {
        ...base,
        framesDecoded: s.framesDecoded ?? null,
        keyFramesDecoded: s.keyFramesDecoded ?? null,
        pliCount: s.pliCount ?? null,
        freezeCount: s.freezeCount ?? null,
        frameJitterMs: s.kind === 'video' ? frameJitterMs(s, before) : null,
        frameWidth: s.frameWidth ?? null,
        frameHeight: s.frameHeight ?? null,
        packetsLost: s.packetsLost ?? null,
        packetsReceived: s.packetsReceived ?? null,
        bytesReceived: s.bytesReceived ?? null
      }
    }
    return { ...base, missing: 'inbound-rtp' }
  } catch (err) {
    return { ...base, error: String(err?.message ?? err) }
  }
}

async function producerStats(producer) {
  const base = {
    producerId: producer.id,
    kind: producer.kind,
    produced: producer.appData?.produced ?? null,
    paused: producer.paused ?? null
  }
  try {
    const report = await producer.getStats()
    // Simulcast has one outbound-rtp per layer; the widest one stands for the producer.
    let best = null
    for (const s of report.values()) {
      if (s.type !== 'outbound-rtp') continue
      if (!best || (s.frameWidth ?? 0) > (best.frameWidth ?? 0)) best = s
    }
    if (!best) return { ...base, missing: 'outbound-rtp' }
    return {
      ...base,
      codec: report.get(best.codecId)?.mimeType ?? null,
      encoderImplementation: best.encoderImplementation ?? null,
      framesEncoded: best.framesEncoded ?? null,
      keyFramesEncoded: best.keyFramesEncoded ?? null,
      frameWidth: best.frameWidth ?? null,
      frameHeight: best.frameHeight ?? null,
      qualityLimitationReason: best.qualityLimitationReason ?? null
    }
  } catch (err) {
    return { ...base, error: String(err?.message ?? err) }
  }
}

// The native call's microphone and the remote microphones it plays join the lists in the same
// shapes, from its process's last stats (`native: true`; the counts of a second ago), and so do
// the pictures and streams' sounds it receives (a Chromium consumer's own getStats() is empty).
async function rtcStats() {
  const native = getNativeVoice()
  const entries = [...getRemoteConsumers().values()].filter((e) => e.consumer && !e.consumer.closed)
  const [consumerList, producerList] = await Promise.all([
    Promise.all(
      entries.map((entry) =>
        entry.native
          ? nativeStreamConsumerStats(entry, native?.stats ?? null)
          : consumerStats(entry)
      )
    ),
    Promise.all(localProducers().map(producerStats))
  ])
  if (native) {
    for (const sink of native.sinks) {
      consumerList.push(nativeConsumerStats(sink, nativeSinkStats(native.stats, sink.sinkNode)))
    }
    if (native.sourceId != null) {
      producerList.push(nativeProducerStats(native.sourceId, native.stats?.mic ?? null))
    }
  }
  return { consumers: consumerList, producers: producerList }
}

// The msid of each m-section of an SDP: mid -> { stream, track }.
function msidByMid(sdp) {
  const byMid = new Map()
  const sections = String(sdp ?? '').split(/\r?\nm=/)
  for (const section of sections.slice(1)) {
    const mid = /\r?\na=mid:(\S+)/.exec(section)?.[1]
    const msid = /\r?\na=msid:(\S+) (\S+)/.exec(section)
    if (mid != null) byMid.set(mid, msid ? { stream: msid[1], track: msid[2] } : null)
  }
  return byMid
}

const INBOUND_FIELDS = [
  'estimatedPlayoutTimestamp',
  'jitterBufferDelay',
  'jitterBufferEmittedCount',
  'jitterBufferTargetDelay',
  'jitterBufferMinimumDelay',
  'concealedSamples',
  'concealmentEvents',
  'totalSamplesReceived',
  // Not the receiver's own audioLevel: it reads 0, as the app pulls tracks through a muted
  // element (streamSoundLevel reads the decoded sound instead).
  'packetsReceived',
  'packetsLost',
  'framesDecoded',
  'timestamp'
]

// The received streams' picture and sound as Chromium syncs them, from ONE getStats() of the
// receive PeerConnection, so the two playout estimates are read at the same moment:
// { at, streams: { [streamKey]: { owner, video, audio } } }, each of video and audio the stream's
// live sink of that kind or null: { consumerId, sourceKind, mid, msid: { stream, track } (from
// the remote description), jitterBufferTarget (the receiver's setting), inbound: the inbound-rtp
// fields above }. Plain data only.
// A picture or a stream's sound the native call receives is listed in the same place, `native:
// true`, with the process's own numbers of that sink in the place of the msid and inbound fields
// (soup/nativeStreamRows.js): a picture's sync offset, a sound's hold and delay.
async function streamSync() {
  const transport = getConsumerTransport()
  const chromium = transport != null && !transport.closed
  const native = getNativeVoice()
  const report = chromium ? await transport.getStats() : new Map()
  // mediasoup-client keeps the PeerConnection on its handler; the msid is only in the SDP.
  const msids = msidByMid(chromium ? transport.handler?._pc?.remoteDescription?.sdp : null)
  const inboundByMid = new Map()
  const inboundByTrack = new Map()
  for (const s of report.values()) {
    if (s.type !== 'inbound-rtp') continue
    if (s.mid != null) inboundByMid.set(String(s.mid), s)
    if (s.trackIdentifier != null) inboundByTrack.set(s.trackIdentifier, s)
  }
  const streams = {}
  for (const entry of getRemoteConsumers().values()) {
    const consumer = entry.consumer
    const source = consumer?.appData?.source
    if (!consumer || consumer.closed || source?.streamKey == null) continue
    if (entry.native) {
      const stream = (streams[source.streamKey] ??= {
        owner: ownerOf(entry),
        video: null,
        audio: null
      })
      stream[entry.kind] = {
        sourceKind: source.kind ?? null,
        ...nativeStreamSyncEntry(entry, native?.stats ?? null)
      }
      continue
    }
    if (!chromium) continue
    const mid = consumer.localId == null ? null : String(consumer.localId)
    const inbound = inboundByMid.get(mid) ?? inboundByTrack.get(consumer.track?.id) ?? null
    const stream = (streams[source.streamKey] ??= {
      owner: ownerOf(entry),
      video: null,
      audio: null
    })
    stream[entry.kind] = {
      consumerId: entry.consumerId,
      sourceKind: source.kind ?? null,
      mid,
      msid: msids.get(mid) ?? null,
      jitterBufferTarget: consumer.rtpReceiver?.jitterBufferTarget ?? null,
      inbound: inbound
        ? Object.fromEntries(INBOUND_FIELDS.map((field) => [field, inbound[field] ?? null]))
        : null
    }
  }
  return { at: Date.now(), streams }
}

// The decoded sound of the received stream `streamKey` (its StreamAudio sink) as this viewer gets
// it, before the app's own gain: the track read for `ms` through an analyser every 50 ms, in an
// AudioContext of its own that plays nothing, closed afterwards. { rms, peak } in dBFS, null for
// digital silence; null without such a sink.
// A stream's sound the native call plays is not in this window at all (its process mixes it), so
// there is none to read: null, as for a stream without sound; its numbers are in rtcStats().
async function streamSoundLevel(streamKey, ms = 2000) {
  const entry = [...getRemoteConsumers().values()].find((e) => {
    const source = e.consumer?.appData?.source
    return (
      !e.native &&
      !e.consumer?.closed &&
      source?.kind === 'StreamAudio' &&
      source.streamKey === streamKey
    )
  })
  const track = entry?.consumer?.track
  if (!track || track.readyState !== 'live') return null
  const context = new AudioContext()
  const source = context.createMediaStreamSource(new MediaStream([track]))
  const analyser = context.createAnalyser()
  const silent = context.createGain()
  silent.gain.value = 0
  source.connect(analyser)
  analyser.connect(silent)
  silent.connect(context.destination)
  const buffer = new Float32Array(analyser.fftSize)
  let squares = 0
  let count = 0
  let peak = 0
  try {
    await context.resume()
    for (const end = Date.now() + ms; Date.now() < end; ) {
      await new Promise((resolve) => setTimeout(resolve, 50))
      analyser.getFloatTimeDomainData(buffer)
      for (const value of buffer) {
        squares += value * value
        peak = Math.max(peak, Math.abs(value))
      }
      count += buffer.length
    }
  } finally {
    source.disconnect()
    analyser.disconnect()
    silent.disconnect()
    await context.close()
  }
  const dbfs = (value) => (value > 0 ? Math.round(200 * Math.log10(value)) / 10 : null)
  return { rms: dbfs(count ? Math.sqrt(squares / count) : 0), peak: dbfs(peak) }
}

// The live screen share's native engine (soup/nativeShare.js): whether the share is native, its
// source id, the sidecar's pid, its last stats and its event history. No key material.
function nativeShare() {
  const ctx = getShareContexts().find((share) => share.type === 'screen')
  if (!ctx) return { sharing: false, native: false }
  const info = ctx.producer?.native ? ctx.producer.testInfo() : null
  return info ? { sharing: true, ...info } : { sharing: true, native: false }
}

// The native shares' preview pictures (soup/nativeShare.js): per share its requests, counts and
// canvas size, kept past its end, and how many preview events reached this window per sidecar
// pid and when the last one did (heard here too, so a picture after a share's end is seen).
// Counts and times only, never a picture. `streamBehind`: a stream preview of this run could not
// keep up, so shares start with the JPEGs; setStreamPreviewBehind sets or clears it.
const previewEvents = new Map()

function listenForPreviews() {
  // `frames` and `lastFrameAt` for the stream preview's frames.
  window.api?.mediaEngine?.onEvent?.((event) => {
    if (event?.type !== 'preview' && event?.type !== 'preview_frame') return
    const entry = previewEvents.get(event.pid) ?? {
      count: 0,
      lastAt: null,
      frames: 0,
      lastFrameAt: null
    }
    if (event.type === 'preview') {
      entry.count++
      entry.lastAt = Date.now()
    } else {
      entry.frames++
      entry.lastFrameAt = Date.now()
    }
    previewEvents.set(event.pid, entry)
  })
}

function nativePreview() {
  return {
    shares: nativePreviewTally(),
    events: [...previewEvents].map(([pid, entry]) => ({ pid, ...entry })),
    streamBehind: streamPreviewBehind()
  }
}

// The voice process's synthetic picture source, shown as the app shows a watched stream: the
// call's voice process (started with its test hooks under the harness) hands out a test pattern
// on this window's frame channel, and the sink's MediaStream (soup/nativeVideo.js) is handed to
// the app through onVideoStream as a screen share's, so it gets a tile like one. The tile's
// client, producer and consumer ids are the test's own (`test-video-<sink>`), unknown to the node,
// so watch intent and view roles pass them by.
const testVideoId = (sink) => `test-video-${sink}`

function nativeCallPid() {
  const pid = getVoicePath()?.native?.pid
  if (!Number.isSafeInteger(pid)) throw new Error('no native call: join with native voice on')
  return pid
}

// options: test_video_source's body ({ sink, width, height, fps, coded_height?, surfaces?,
// modifiers?, pattern?, clip? }). Resolves with the tile's ids once the source started.
async function startTestVideo(options) {
  const pid = nativeCallPid()
  await nativeVideo.open(pid)
  const sink = options?.sink
  const stream = nativeVideo.stream(sink)
  if (!(await window.api.nativeVoice.request(pid, 'test_video_source', options))) {
    nativeVideo.removeSink(sink)
    throw new Error('test_video_source was not written: the voice process has no test hooks')
  }
  const id = testVideoId(sink)
  getCallbacks().onVideoStream?.({
    stream,
    kind: 'video',
    consumerId: id,
    producerId: id,
    clientId: id,
    producedType: 'ScreenShare',
    codec: 'native test',
    paused: false
  })
  return { sink, pid, producerId: id, tileId: `${id}:screen` }
}

// Stops the sink's source, ends its stream and takes its tile away, as a share that ended.
async function stopTestVideo(sink) {
  const pid = nativeCallPid()
  await window.api.nativeVoice.request(pid, 'test_video_source_stop', { sink })
  nativeVideo.removeSink(sink)
  getCallbacks().onStreamEnded?.(testVideoId(sink))
}

// Makes part of a native video sink fail (test_fail_video): part 'hardware' takes its hardware
// decoder as failed so software takes over, 'sink' fails the sink. Resolves once the request is
// written; the outcome comes as the process's video_sink_opened or video_sink_failed.
async function failTestVideo(sink, part) {
  const pid = nativeCallPid()
  if (!Number.isSafeInteger(sink)) throw new Error('failVideo needs the sink node')
  if (part !== 'hardware' && part !== 'sink')
    throw new Error("failVideo's part is 'hardware' or 'sink'")
  if (!(await window.api.nativeVoice.request(pid, 'test_fail_video', { sink, part }))) {
    throw new Error('test_fail_video was not written: the voice process has no test hooks')
  }
}

// The voice process's test_video_source_stats answer (its counters since the last ask).
function testVideoSourceStats(timeoutMs = 3000) {
  const pid = nativeCallPid()
  return new Promise((resolve, reject) => {
    let unsubscribe = () => {}
    const timer = setTimeout(() => {
      unsubscribe()
      reject(new Error('no test_video_source_stats in time'))
    }, timeoutMs)
    unsubscribe = window.api.nativeVoice.onEvent((event) => {
      if (event?.pid !== pid || event.name !== 'test_video_source_stats') return
      clearTimeout(timer)
      unsubscribe()
      resolve(event.body)
    })
    window.api.nativeVoice.request(pid, 'test_video_source_stats', {}).then((written) => {
      if (written) return
      clearTimeout(timer)
      unsubscribe()
      reject(new Error('test_video_source_stats was not written'))
    })
  })
}

// Desktop-notification settings for a test: the master switch, the taskbar flash, a row's
// desktop toggle and a row's three-way state ('off' | 'on' | 'pin'), handed to the modules the popup gate reads, as
// SettingsContext mirrors them in. Laid over what the profile has saved and never saved
// themselves, so a reload goes back to the saved ones.
const osPrefs = { enabled: null, flash: null, rows: {}, states: {} }

function savedMap(key) {
  try {
    return JSON.parse(localStorage.getItem(key) || '{}') || {}
  } catch {
    return {}
  }
}

function applyOsPrefs() {
  setOsNotifyPrefs({
    enabled: osPrefs.enabled ?? localStorage.getItem('osNotifyEnabled') !== 'false',
    rows: { ...savedMap('osNotifyState'), ...osPrefs.rows },
    flash: osPrefs.flash ?? localStorage.getItem('taskbarFlash') !== 'false'
  })
  setSoundStateMap({ ...savedMap('soundState'), ...osPrefs.states })
}

if (typeof window !== 'undefined' && window.api?.isTestHarness) {
  listenForPreviews()
  window.pylonTest = {
    consumers,
    rtcStats,
    streamSync,
    streamSoundLevel,
    nativeShare,
    nativePreview,
    // Stream attenuation (soup/playback.js), read only: { settings, selfTalking, target,
    // busGain, talkers: [{ clientId, talking }] }. selfTalking is already masked by mute,
    // target is the gain the streams head for, busGain the stream bus's gain now (null
    // without one), talkers every remote mic.
    attenuation: () => getAttenuation(),
    // Which path carries this call's voice: { path: 'native' | 'chromium' | null, opening,
    // receivedMics, knownMics, chromiumOutput: { following, label, deviceId }, native } with
    // `native` only on the native path: { pid, live, failed, sourceId, sendConnected,
    // receiveConnected, opus, input, output, speakerDevice, micLevel, speaking: { sound,
    // talking }, monitor, remoteTalking: [client ids], sinks: [{ sourceId, consumerId, sinkNode,
    // clientId }], stats } (stats: the process's last `stats`, counters only).
    voicePath: () => getVoicePath(),
    // The output Chromium's own sounds (stream audio, UI sounds) use while native voice plays on
    // an OS device: { following, label (the native output's OS name, null for the OS default),
    // deviceId (Chromium's output id, 'default' for its default), match ('exact', 'loose',
    // 'contains', 'contained', 'none', 'os-default', 'enumerate-failed'; null while not
    // following), chromiumLabel (the Chromium output's label it matched) }.
    chromiumOutput: () => getChromiumOutput(),
    setStreamPreviewBehind: (value) => setStreamPreviewBehind(value === true),
    // Keeps the pictures and streams' sounds received from now on with Chromium while voice
    // stays native (the call's choice of path reads it, soup/nativeStreams.js). Streams already
    // received stay where they are. Called with a value it sets it (true or false); returns what
    // is set. In memory only: a reload clears it.
    receiveOnChromium: (value) => {
      if (value !== undefined) setHarnessReceiveOnChromium(value === true)
      return harnessKeepsReceiveOnChromium()
    },
    // Keeps the codec a sender chose: while set, neither a screen share's downgrade (software
    // encoder, cpu limitation) nor the webcam's H264 fallback starts, so a rig whose sender has
    // software encoders only can send VP9 or AV1 for longer than a few seconds. Called with a
    // value it sets it (true or false); returns what is set. In memory only: a reload clears it.
    keepSendCodec: (value) => {
      if (value !== undefined) setHarnessKeepSendCodec(value === true)
      return harnessKeepsSendCodec()
    },
    dropVoiceSocket: () => dropVoiceSocket(),
    // The native call's frame channel with the voice process's synthetic picture source (the
    // harness starts Electron with PYLON_NATIVE_VOICE_TEST_HOOKS=1): start(options) and
    // stop(sink) as above; sourceStats() the process's counters; failVideo(sink, 'hardware' |
    // 'sink') makes a received picture's decoder or the sink fail; stats() this window's
    // (soup/nativeVideo.js, the preload's under `bridge`); stream(sink) the sink's MediaStream;
    // close() closes the channel.
    nativeVideo: {
      start: (options) => startTestVideo(options),
      stop: (sink) => stopTestVideo(sink),
      sourceStats: () => testVideoSourceStats(),
      failVideo: (sink, part) => failTestVideo(sink, part),
      stats: () => nativeVideo.stats(),
      stream: (sink) => nativeVideo.stream(sink),
      close: () => nativeVideo.close()
    },
    // Desktop notifications (main/osNotifications.js), which main records instead of showing
    // under PYLON_TEST=1: recorded() lists them ({ key, title, body, target, force }) and the
    // closes of recorded ones ({ key, closed: true }), in order; assumeUnfocused(true) lets
    // them through while a Pylon window has focus. setEnabled, setRow and setRowState set the
    // gate's settings (osPrefs above).
    osNotify: {
      recorded: () => window.api.notifications.testRecorded(),
      assumeUnfocused: (value) => window.api.notifications.testAssumeUnfocused(value === true),
      setEnabled: (value) => {
        osPrefs.enabled = value === true
        applyOsPrefs()
      },
      // { count, flashing: [keys] }: the unread badge and what the taskbar flashes for
      // (main/attention.js), which main only notes down under PYLON_TEST=1.
      attention: () => window.api.attention.testState(),
      setFlash: (value) => {
        osPrefs.flash = value === true
        applyOsPrefs()
      },
      setRow: (id, value) => {
        osPrefs.rows[id] = value === true
        applyOsPrefs()
      },
      setRowState: (id, state) => {
        osPrefs.states[id] = state
        applyOsPrefs()
      }
    }
  }
}
