// The sync viewer: mediasoup-client and the client's own E2EE worker, unmodified, receiving a
// share's picture and sound from the sync rig, and recording what a viewer would see and hear.
// sync.mjs drives it through `window.sync` and drains the records.
//
// Records (all times on this page's performance clock, ms, unless named otherwise):
//  frames      one per picture the compositor was handed (requestVideoFrameCallback): its expected
//              display time, presentation time, the frame's metadata, and the mean luma of the
//              middle of the flash square
//  onsets      one per pulse found in the decoded sound by an AudioWorklet: the context frame of
//              its first sample over the threshold, its end and peak
//  outputTimes AudioContext.getOutputTimestamp() every 100 ms, to put context frames on this clock
//  sources     the sound receiver's getSynchronizationSources() whenever it changed (polled every
//              2 ms): the RTP timestamp NetEq handed out last and when
//  stats       one getStats() every 250 ms: both inbound-rtp reports and media-playout
//  clock       Date.now() against performance.timeOrigin + performance.now()
import { Device } from 'mediasoup-client'
import E2eeWorker from '../../../src/renderer/src/lib/e2ee/worker.js?worker'

// The pulse finder. A pulse starts at the first sample over HIGH after at least 300 ms under QUIET
// (the codec's pre-echo before an onset stays under it) and ends after 10 ms under LOW. Its input
// is passed through to its output untouched.
const WORKLET = `
const HIGH = 0.05
const QUIET = 0.025
const LOW = 0.01
class PulseFinder extends AudioWorkletProcessor {
  constructor() {
    super()
    this.quiet = 0
    this.inPulse = false
    this.onset = 0
    this.peak = 0
    this.low = 0
    this.quantum = 0
  }
  process(inputs, outputs) {
    const input = inputs[0]
    const output = outputs[0]
    const quietNeeded = sampleRate * 0.3
    const endAfter = sampleRate * 0.01
    if (input && input.length > 0) {
      const channel = input[0]
      for (let i = 0; i < channel.length; i++) {
        const v = Math.abs(channel[i])
        if (!this.inPulse) {
          if (v > HIGH && this.quiet >= quietNeeded) {
            this.inPulse = true
            this.onset = currentFrame + i
            this.peak = v
            this.low = 0
          } else if (v < QUIET) {
            this.quiet++
          } else {
            this.quiet = 0
          }
        } else {
          if (v > this.peak) this.peak = v
          if (v < LOW) {
            this.low++
            if (this.low >= endAfter) {
              this.port.postMessage({ onset: this.onset, end: currentFrame + i - this.low + 1, peak: this.peak })
              this.inPulse = false
              this.quiet = this.low
            }
          } else {
            this.low = 0
          }
        }
      }
      for (let c = 0; c < output.length; c++) output[c].set(input[Math.min(c, input.length - 1)])
    }
    if ((this.quantum++ & 1023) === 0) this.port.postMessage({ alive: currentFrame })
    return true
  }
}
registerProcessor('pulse-finder', PulseFinder)
`

const INBOUND = [
  'ssrc', 'kind', 'mid', 'trackIdentifier', 'packetsReceived', 'packetsLost', 'jitter', 'bytesReceived',
  'jitterBufferDelay', 'jitterBufferTargetDelay', 'jitterBufferMinimumDelay', 'jitterBufferEmittedCount',
  'estimatedPlayoutTimestamp', 'lastPacketReceivedTimestamp', 'nackCount', 'playoutId',
  'totalSamplesReceived', 'concealedSamples', 'silentConcealedSamples', 'concealmentEvents',
  'insertedSamplesForDeceleration', 'removedSamplesForAcceleration', 'totalSamplesDuration',
  'fecPacketsReceived', 'fecPacketsDiscarded', 'totalProcessingDelay',
  'framesDecoded', 'framesDropped', 'framesReceived', 'framesPerSecond', 'keyFramesDecoded',
  'freezeCount', 'totalFreezesDuration', 'totalDecodeTime', 'totalInterFrameDelay', 'frameWidth',
  'frameHeight', 'decoderImplementation', 'pliCount', 'firCount', 'totalAssemblyTime'
]
const PLAYOUT = ['synthesizedSamplesDuration', 'synthesizedSamplesEvents', 'totalSamplesDuration', 'totalPlayoutDelay', 'totalSamplesCount']

const worker = new E2eeWorker({ name: 'pylon-e2ee' })
worker.onmessage = ({ data }) => {
  if (data.type === 'keyframe') console.log(`[sync] worker asks for a key frame for transform ${data.id}`)
}
worker.onerror = (event) => console.error('[sync] worker error:', event.message ?? event)

const video = document.getElementById('video')
const canvas = document.createElement('canvas')
canvas.width = 8
canvas.height = 8
const pixels = canvas.getContext('2d', { willReadFrequently: true })

let device = null
let transport = null
let videoConsumer = null
let audioConsumer = null
let audioElement = null
let context = null
let nextTransform = 1
let frameCallback = null
const timers = []
const records = { frames: [], onsets: [], outputTimes: [], sources: [], stats: [], clock: [], events: [] }
let info = {}

function event(name, detail = {}) {
  records.events.push({ name, at: performance.now(), unixMs: Date.now(), ...detail })
}

// The flash square in a `width` by `height` picture (native/media-engine/PROTOCOL.md, the tone):
// its middle half, where the encoder leaves its edges alone.
function flashMiddle(width, height) {
  const side = Math.max(Math.floor(height / 16) * 2, 16)
  const pad = 2 * Math.max(Math.floor(height / 120), 2)
  const x = Math.max(width - pad - side, 0)
  const y = Math.max(height - pad - side, 0)
  return [x + side / 4, y + side / 4, side / 2, side / 2]
}

function onFrame(now, meta) {
  let luma = null
  try {
    const [sx, sy, sw, sh] = flashMiddle(meta.width, meta.height)
    pixels.drawImage(video, sx, sy, sw, sh, 0, 0, 8, 8)
    const { data } = pixels.getImageData(0, 0, 8, 8)
    let sum = 0
    for (let i = 0; i < data.length; i += 4) sum += 0.2126 * data[i] + 0.7152 * data[i + 1] + 0.0722 * data[i + 2]
    luma = sum / (data.length / 4)
  } catch (err) {
    event('frame-read-failed', { message: String(err?.message ?? err) })
  }
  records.frames.push([
    meta.expectedDisplayTime,
    meta.presentationTime,
    now,
    meta.mediaTime,
    meta.presentedFrames,
    meta.captureTime ?? null,
    meta.receiveTime ?? null,
    meta.rtpTimestamp ?? null,
    luma,
    meta.width,
    meta.height,
    meta.processingDuration ?? null
  ])
  frameCallback = video.requestVideoFrameCallback(onFrame)
}

function pick(stat, fields) {
  return Object.fromEntries(fields.filter((f) => stat[f] !== undefined).map((f) => [f, stat[f]]))
}

async function sampleStats() {
  const at = performance.now()
  const report = await transport.getStats()
  const sample = { at, unixMs: Date.now(), video: null, audio: null, playout: [] }
  report.forEach((stat) => {
    if (stat.type === 'inbound-rtp' && (stat.kind === 'video' || stat.kind === 'audio')) {
      // After a codec change the stream that ended may still be listed: the one with the
      // consumer's track.
      const track = stat.kind === 'video' ? videoConsumer?.track : audioConsumer?.track
      const current = !stat.trackIdentifier || !track || stat.trackIdentifier === track.id
      if (current || !sample[stat.kind]) sample[stat.kind] = { timestamp: stat.timestamp, ...pick(stat, INBOUND) }
    } else if (stat.type === 'media-playout') {
      sample.playout.push({ id: stat.id, timestamp: stat.timestamp, ...pick(stat, PLAYOUT) })
    }
  })
  records.stats.push(sample)
}

let lastSource = null
function pollSources() {
  const receiver = audioConsumer?.rtpReceiver
  if (!receiver) return
  const [source] = receiver.getSynchronizationSources()
  if (!source) return
  if (lastSource && lastSource.rtpTimestamp === source.rtpTimestamp && lastSource.timestamp === source.timestamp) return
  lastSource = { rtpTimestamp: source.rtpTimestamp, timestamp: source.timestamp }
  records.sources.push([source.timestamp, source.rtpTimestamp, performance.now(), Date.now(), source.audioLevel ?? null])
}

function sampleClock() {
  for (let i = 0; i < 20; i++) {
    const before = performance.now()
    const wall = Date.now()
    const after = performance.now()
    records.clock.push([performance.timeOrigin, before, wall, after])
  }
}

function sampleOutputTime() {
  if (!context) return
  const { contextTime, performanceTime } = context.getOutputTimestamp()
  records.outputTimes.push([contextTime, performanceTime, context.currentTime, performance.now(), context.baseLatency ?? null, context.outputLatency ?? null])
}

// The receive transform of the client's E2EE worker for one consumer.
function transformFor(consumer, tag) {
  const id = nextTransform++
  const codec = consumer.rtpParameters.codecs[0].mimeType
  return {
    id,
    options: { id, role: 'recv', kind: consumer.kind, codec, owner: info.owner, source: { tag, streamKey: info.streamKey } }
  }
}

// The stream id each consumer gets: one for both (as the app), one each, or none (then
// mediasoup-client takes the msid or the CNAME of the RTP parameters).
function streamIds(group) {
  if (group === 'shared') return { video: info.sharedStreamId, audio: info.sharedStreamId }
  if (group === 'separate') return { video: 'sync-picture-alone', audio: 'sync-sound-alone' }
  return { video: undefined, audio: undefined }
}

async function consumeVideo(parameters, options) {
  const ids = streamIds(options.group)
  let transformId = null
  const consumer = await transport.consume({
    ...parameters,
    streamId: ids.video,
    onRtpReceiver: (receiver) => {
      if (info.e2ee) {
        const transform = transformFor(parameters, 3)
        transformId = transform.id
        receiver.transform = new RTCRtpScriptTransform(worker, transform.options)
      }
      if (options.videoTarget != null) receiver.jitterBufferTarget = options.videoTarget
    }
  })
  return { consumer, transformId }
}

window.sync = {
  // `e2ee` is the worker's config message without its type; `info`: owner, stream key, e2ee.
  async setup({ routing, e2ee, owner, streamKey, sharedStreamId }) {
    info = { owner, streamKey, sharedStreamId, e2ee: routing.e2ee }
    if (routing.e2ee) worker.postMessage({ type: 'config', ...e2ee })
    device = new Device()
    await device.load({ routerRtpCapabilities: routing.routerRtpCapabilities })
    transport = device.createRecvTransport(routing.transport)
    transport.on('connect', ({ dtlsParameters }, callback, errback) => {
      window.syncConnect(dtlsParameters).then(callback, errback)
    })
    transport.on('connectionstatechange', (state) => event('transport', { state }))
    sampleClock()
    return { rtpCapabilities: device.rtpCapabilities, handler: device.handlerName, timeOrigin: performance.timeOrigin }
  },

  // `options`: group ('shared' | 'separate' | 'cname'), audioTarget (ms or null),
  // videoTarget (ms or null), playout ('element' | 'webaudio').
  async consume({ video: videoParameters, audio: audioParameters }, options) {
    const ids = streamIds(options.group)
    const made = await consumeVideo(videoParameters, options)
    videoConsumer = made.consumer
    let audioTransformId = null
    audioConsumer = await transport.consume({
      ...audioParameters,
      streamId: ids.audio,
      onRtpReceiver: (receiver) => {
        if (info.e2ee) {
          const transform = transformFor(audioParameters, 4)
          audioTransformId = transform.id
          receiver.transform = new RTCRtpScriptTransform(worker, transform.options)
        }
        // Set before the resume so the first decoded packets use it, as the app does.
        if (options.audioTarget != null) receiver.jitterBufferTarget = options.audioTarget
      }
    })
    event('consumed', { group: options.group, audioTarget: options.audioTarget, videoTarget: options.videoTarget, playout: options.playout })

    video.srcObject = new MediaStream([videoConsumer.track])
    frameCallback = video.requestVideoFrameCallback(onFrame)
    video.play().catch((err) => event('video-play-failed', { message: String(err?.message ?? err) }))

    // The sound: a plain element, or the app's arrangement (a muted element keeps the track
    // pulled, the sound goes through WebAudio). The pulse finder hangs off the track in a context
    // of the app's settings either way: in the app's arrangement it is that context, beside the
    // sound's path.
    const stream = new MediaStream([audioConsumer.track])
    audioElement = document.createElement('audio')
    audioElement.srcObject = stream
    audioElement.autoplay = true
    audioElement.muted = options.playout === 'webaudio'
    document.body.appendChild(audioElement)
    audioElement.play().catch((err) => event('audio-play-failed', { message: String(err?.message ?? err) }))
    // As src/renderer/src/lib/soup/playback.js makes its playback context.
    context = new AudioContext({ sampleRate: 48000 })
    await context.audioWorklet.addModule(URL.createObjectURL(new Blob([WORKLET], { type: 'application/javascript' })))
    const source = context.createMediaStreamSource(stream)
    const finder = new AudioWorkletNode(context, 'pulse-finder', { numberOfInputs: 1, numberOfOutputs: 1, outputChannelCount: [2] })
    finder.port.onmessage = ({ data }) => {
      if (data.onset != null) records.onsets.push([data.onset, data.end, data.peak])
      else event('worklet-alive', { frame: data.alive })
    }
    const silent = context.createGain()
    silent.gain.value = 0
    source.connect(finder)
    finder.connect(silent)
    silent.connect(context.destination)
    if (options.playout === 'webaudio') {
      // source -> gain -> stream bus -> destination, as buildAudioGraph and streamBusFor.
      const gain = context.createGain()
      const bus = context.createGain()
      source.connect(gain)
      gain.connect(bus)
      bus.connect(context.destination)
    }
    if (context.state !== 'running') await context.resume()

    timers.push(setInterval(pollSources, 2))
    timers.push(setInterval(sampleOutputTime, 100))
    timers.push(setInterval(() => sampleStats().catch((err) => event('stats-failed', { message: String(err) })), 250))
    timers.push(setInterval(sampleClock, 5000))
    sampleOutputTime()
    return {
      video: { id: videoConsumer.id, codec: videoConsumer.rtpParameters.codecs[0].mimeType, transformId: made.transformId, cname: videoParameters.rtpParameters.rtcp?.cname },
      audio: { id: audioConsumer.id, codec: audioConsumer.rtpParameters.codecs[0].mimeType, transformId: audioTransformId, cname: audioParameters.rtpParameters.rtcp?.cname },
      context: { sampleRate: context.sampleRate, baseLatency: context.baseLatency, outputLatency: context.outputLatency, state: context.state },
      audioTargetRead: audioConsumer.rtpReceiver?.jitterBufferTarget ?? null,
      videoTargetRead: videoConsumer.rtpReceiver?.jitterBufferTarget ?? null
    }
  },

  // The picture's consumer after a codec change, in the same group. `order`: 'new-first' makes
  // the new consumer, then closes the old (as a viewer that hears of the new source before the
  // old one goes); 'old-first' closes the old one first.
  async replaceVideo(parameters, options, order = 'new-first') {
    const old = videoConsumer
    if (order === 'old-first') old?.close()
    const made = await consumeVideo(parameters, options)
    videoConsumer = made.consumer
    video.srcObject = new MediaStream([videoConsumer.track])
    // One chain of frame callbacks across the new source, whether or not the load dropped it.
    if (frameCallback != null) video.cancelVideoFrameCallback(frameCallback)
    frameCallback = video.requestVideoFrameCallback(onFrame)
    video.play().catch((err) => event('video-play-failed', { message: String(err?.message ?? err) }))
    if (order !== 'old-first') old?.close()
    event('video-replaced', { codec: videoConsumer.rtpParameters.codecs[0].mimeType, order })
    return { id: videoConsumer.id, codec: videoConsumer.rtpParameters.codecs[0].mimeType, order }
  },

  event,

  // Everything recorded since the last drain.
  drain() {
    const out = {}
    for (const [key, list] of Object.entries(records)) out[key] = list.splice(0, list.length)
    return out
  },

  stop() {
    for (const timer of timers) clearInterval(timer)
    sampleClock()
  }
}
