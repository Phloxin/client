// A screen share whose video the native media engine sends: a pylon-media-host sidecar the
// main process runs (main/mediaEngine.js), on a send transport of its own on the session,
// sealed with this client's own sender key and a kid of its own from the E2EE worker, in H264
// (High or Baseline) or AV1 (soup/nativeCodec.js). On with the "Native screen share" setting
// (Advanced settings, Wayland and Windows), or PYLON_NATIVE_SHARE, which wins over it: `screen`
// as the setting does, `file:<H264 file, or IVF for AV1>` and the picture comes from that file,
// `pattern:<width>x<height>@<fps>` and the sidecar draws its test pattern and encodes it on the
// GPU, `off` for none. The main process decides (main/nativeShareSource.js) and says which in
// its status. For the screen the sidecar captures it (captureNativeScreen first): on Wayland
// through the desktop portal, on Windows the source the app's picker chose, which the main
// process holds.
//
// startNativeShare resolves with a producer-like object that screenShare.js keeps in the share
// context's `producer`, so stop, pause, the server ending the share and replacement treat it
// like a Chromium producer. Closing it closes the sidecar and its transport. A failure once it
// is live goes to onFailed, and screenShare carries the share on through Chromium. Its
// changeCodec changes the codec on the same capture and transport (the sidecar's set_codec):
// the new stream's source replaces the old one on the node, so its `id` changes. An encoder
// that did not open goes to onEncoderFailed, the sidecar going on and sending nothing.
//
// The sidecar can send the share's sound too, on the same transport (soup/nativeShareAudio.js):
// a StreamAudio source in the same stream, whose producer-like object is `audioProducer`. A
// codec change leaves it alone. Sound that cannot be had, or ends, leaves the share video-only.
//
// The frame key never goes into a log, an error or the test hooks.
import { e2eeEngineKey, e2eeReleaseEngineKey } from '../e2ee'
import { nativeShareBitrates } from '../nativeShareBitrate'
import { screenEncodingFor } from '../screenVideoProfile'
import { engineDtlsParameters } from './auxTransport'
import { nativeCodecLabel, nativeCodecMime } from './nativeCodec'
import { createNativeShareAudio } from './nativeShareAudio'
import {
  STREAM_PREVIEW_HOLD_MS,
  createPreviewGate,
  createPreviewPainter,
  previewFps,
  previewRequest
} from './nativePreview'
import { base64Bytes, chooseStreamPreview, createStreamPreviewDecoder } from './nativeStreamPreview'
import { SHARE_RATE_INTERVAL_MS, createShareRateLog, nativeRateSample } from './shareRate'

// The file source's rate and the size its maximum bitrate is worked out for.
const FILE_FPS = 30
const FILE_SIZE = { width: 1280, height: 720 }
// The AAD source tag of a Stream (e2ee/index.js, SOURCE_TAG).
const STREAM_SOURCE_TAG = 3
const CONNECT_TIMEOUT_MS = 10_000
// ICE that stays disconnected this long counts as the engine failing.
const DISCONNECTED_FAIL_MS = 5_000
// Once connected the sidecar sends stats every second. None for this long counts as the
// engine failing (a hung sidecar).
const STATS_STALL_MS = 5_000
const HISTORY_LIMIT = 500
// The failure reason of a screen capture that ended by itself.
const CAPTURE_ENDED = 'engine-closed-capture_ended'

// What a native share that could not start throws when its screen capture
// ended meanwhile: the share ends, it does not fall back.
export class NativeCaptureEndedError extends Error {
  constructor() {
    super('The shared screen or window went away')
    this.name = 'NativeCaptureEndedError'
  }
}

const failedBeforeLive = (reason) => new Error(`media engine failed before it was live (${reason})`)

function mediaEngine() {
  return typeof window === 'undefined' ? null : (window.api?.mediaEngine ?? null)
}

// What a native share sends, from main's status (nativeEngineStatus): { screen: true },
// { file: true } (main holds the file's path), { pattern: { width, height, fps } }, or null.
export function nativeShareSource(status) {
  switch (status?.source) {
    case 'screen':
      return { screen: true }
    case 'file':
      return { file: true }
    case 'pattern': {
      const { width, height, fps } = status.pattern ?? {}
      const positive = [width, height, fps].every((v) => Number.isInteger(v) && v > 0)
      return positive ? { pattern: { width, height, fps } } : null
    }
    default:
      return null
  }
}

let nextCapture = 1

// For the screen source: starts the sidecar and asks it for the screen, at most maxFps frames
// a second, waiting as long as the person takes in the portal on Wayland (on Windows the picker
// chose already). Returns { result, cancel }. `result` resolves with { width, height, format,
// dmabuf, pid, codecs } (codecs: the sidecar's hello.codecs), or { cancelled: true } when the
// person said no (the sidecar is closed then), and rejects when the portal or the sidecar
// failed or `cancel` closed the capture while it was still pending.
export function captureNativeScreen({ maxFps } = {}) {
  const engine = mediaEngine()
  if (!engine?.capture) {
    return {
      result: Promise.reject(new Error('The native media engine cannot capture')),
      cancel: () => {}
    }
  }
  const id = nextCapture++
  return {
    result: engine.capture({ maxFps, id }),
    cancel: () => void engine.cancelCapture?.(id).catch(() => {})
  }
}

// The size the encoder sends for a capture under the picker's maximum: scaled
// down to fit, never up, even sides (as the sidecar works it out).
function fittedSize(width, height, maxWidth, maxHeight) {
  const even = (v) => Math.max(v & ~1, 2)
  if (width <= maxWidth && height <= maxHeight) return { width: even(width), height: even(height) }
  const scale = Math.min(maxWidth / width, maxHeight / height)
  return { width: even(Math.round(width * scale)), height: even(Math.round(height * scale)) }
}

const SOURCE_KINDS = new Set(['screen', 'file', 'pattern'])

// Whether the main process can run the sidecar at all, the codecs and audio backends the last
// sidecar's hello listed (null while none has said hello), the test sound native shares send
// instead of the picker's ('tone' under the e2e harness, else null), the configured source's
// kind ('screen', 'file', 'pattern' or null) with the pattern's { width, height, fps }, whether
// the setting's row is shown, PYLON_NATIVE_PREVIEW's { fps, max_width, max_height } in
// development (else null), and the bitrate limit setting as stored (else null;
// lib/nativeShareBitrate.js checks it): { available, codecs, audioBackends, testAudio, source,
// pattern, settingShown, preview, maxBitrateMbps }. Asked anew at each share.
export async function nativeEngineStatus() {
  try {
    const status = await mediaEngine()?.available?.()
    const codecs = Array.isArray(status?.codecs) ? status.codecs : null
    const audioBackends = Array.isArray(status?.audioBackends) ? status.audioBackends : null
    const source = SOURCE_KINDS.has(status?.source) ? status.source : null
    const pattern = source === 'pattern' && status?.pattern ? { ...status.pattern } : null
    const override = status?.preview
    const preview =
      override && [override.fps, override.max_width, override.max_height].every(Number.isInteger)
        ? { fps: override.fps, max_width: override.max_width, max_height: override.max_height }
        : null
    return {
      available: status?.available === true,
      codecs,
      audioBackends,
      testAudio: status?.testAudio === 'tone' ? 'tone' : null,
      source,
      pattern,
      settingShown: status?.settingShown === true,
      preview,
      maxBitrateMbps: status?.maxBitrateMbps ?? null
    }
  } catch {
    return {
      available: false,
      codecs: null,
      audioBackends: null,
      testAudio: null,
      source: null,
      pattern: null,
      settingShown: false,
      preview: null,
      maxBitrateMbps: null
    }
  }
}

// The sharer's own preview: the sidecar has no local track, so a canvas stands in. It shows a
// grey card until the sidecar's first preview picture, then the pictures (soup/nativePreview.js).
// Its stream delivers a frame whenever the canvas changes.
function placeholderStream() {
  const canvas = document.createElement('canvas')
  canvas.width = 320
  canvas.height = 180
  const draw = canvas.getContext('2d')
  draw.fillStyle = '#1e1f22'
  draw.fillRect(0, 0, canvas.width, canvas.height)
  draw.fillStyle = '#dbdee1'
  draw.font = '16px sans-serif'
  draw.textAlign = 'center'
  draw.fillText('Native screen share', canvas.width / 2, canvas.height / 2)
  return { stream: canvas.captureStream(), canvas }
}

// Puts a decoded preview picture (an ImageBitmap) or stream preview frame (a VideoFrame) on the
// canvas, which takes its size.
function drawOnCanvas(canvas, image, width, height) {
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width
    canvas.height = height
  }
  canvas.getContext('2d').drawImage(image, 0, 0)
}

function decodePreviewPicture(picture) {
  const bytes = base64Bytes(picture?.jpeg)
  if (!bytes) return Promise.reject(new Error('preview picture is not base64'))
  return createImageBitmap(new Blob([bytes], { type: 'image/jpeg' }))
}

// For the test hooks (PYLON_TEST=1): the preview's counts of the last few native shares, kept
// past their end. Counts, times and the canvas's size only, never a picture.
const PREVIEW_TALLY_LIMIT = 10
const previewTally = []

export function nativePreviewTally() {
  return previewTally.map((entry) => ({
    ...entry,
    requests: entry.requests.map((request) => ({ ...request })),
    counts: { ...entry.counts },
    stream: entry.stream ? { ...entry.stream } : null,
    canvas: { ...entry.canvas }
  }))
}

// Starts the native share step by step. Everything made is unmade when a
// later step fails, and the error is rethrown.
//   streamKey      the backend stream it publishes into (already created)
//   aux            soup/index.js's functions for the share's own send
//                  transport (configureScreenShare)
//   isActive()     false once the share was stopped or superseded
//   superseded()   the error to throw then
//   onFailed(reason)     the live share failed, called at most once
//   onEnded(reason)      the live share's capture ended by itself: the
//                  share ends, no fallback. Called at most once, never with onFailed
//   onEncoderFailed({ codec, message })  the sidecar's encoder did not open in `codec` (its
//                  name for it): nothing is sent until changeCodec or close. Called once live
//   optimizeFor    the share's 'detail' or 'motion'
//   capture        for the screen: captureNativeScreen's result, its sidecar
//                  waiting for `open`
//   video          for the screen: the picker's { width, height, fps }, the
//                  maximum size and the rate
//   codec          'H264High', 'H264' or 'AV1', the sidecar's names (soup/nativeCodec.js)
//   codecs         instead of `codec`, while no sidecar's codecs are known: the share's ordered
//                  list in the sidecar's names. Main opens with the first the sidecar has and
//                  says which
//   configured     what is sent: nativeShareSource() of main's status
//   previewSeen()  whether the sharer's own screen tile is seen now: the preview is asked for
//                  only while it is (setPreviewSeen on the result follows it afterwards)
//   previewOverride  PYLON_NATIVE_PREVIEW's { fps, max_width, max_height } from main's status,
//                  or null (development only)
//   maxBitrateMbps the "Native share bitrate limit" setting from main's status, as stored, or
//                  null for the default (lib/nativeShareBitrate.js)
//   audio          the sound the sidecar is asked for (nativeShareAudioRequest), or null. Main
//                  leaves it out for a sidecar that captures no sound: the result's
//                  audioOnSidecar says whether it took it
//   onAudioError(message)  the sidecar's sound ended once live: the share is video-only. Its
//                  audioProducer is already closed here and on the node
export async function startNativeShare({
  streamKey,
  aux,
  isActive,
  superseded,
  onFailed,
  onEnded,
  onEncoderFailed,
  optimizeFor,
  capture = null,
  video = null,
  codec: firstCodec = 'H264',
  codecs = null,
  configured = null,
  previewSeen = () => false,
  previewOverride = null,
  maxBitrateMbps = null,
  audio = null,
  onAudioError = null
}) {
  const engine = mediaEngine()
  if (!engine || !configured) throw new Error('The native media engine is not configured')
  if (configured.screen && !capture) throw new Error('The screen was not captured')
  // The codec sent now: the one asked for, or with the list its first until main says which it
  // opened; then each changeCodec's.
  const openList = Array.isArray(codecs) && codecs.length > 0 ? [...codecs] : null
  let codec = openList ? openList[0] : firstCodec
  const pattern = configured.pattern ?? null
  // The size and rate the maximum bitrate is worked out for, and what is sent.
  let shape = pattern ?? { ...FILE_SIZE, fps: FILE_FPS }
  let source = pattern
    ? { pattern: { width: pattern.width, height: pattern.height, fps: pattern.fps } }
    : { file: { fps: FILE_FPS } }
  // The size the sidecar sends, for the frame rate line (shareRate.js): the pattern's, the
  // fitted capture's (following capture_changed), none for a file (its size is not known here).
  let sentSize = pattern ? { width: pattern.width, height: pattern.height } : null
  if (configured.screen) {
    const fitted = fittedSize(capture.width, capture.height, video.width, video.height)
    shape = { ...fitted, fps: video.fps }
    source = { screen: { fps: video.fps, max_width: video.width, max_height: video.height } }
    sentSize = fitted
  }

  const history = []
  const note = (name, fields = {}) => {
    history.push({ name, t: Date.now(), ...fields })
    if (history.length > HISTORY_LIMIT) history.shift()
  }

  // A capture's sidecar is ours already, and runs until closed.
  let pid = capture?.pid ?? null
  let lastStats = null
  let live = false
  let failed = false
  let closed = false
  let paused = false
  let connected = false
  let disconnectedTimer = null
  let statsTimer = null
  // The frame rate line every 5 seconds while live (shareRate.js), and its interval.
  let rateTimer = null
  let rateLog = null
  let keyEngine = null
  let sourceId = null
  // What aux.create() gave: the share's transport on the session it was made on.
  let auxHandle = null
  // The share's sound on that transport (nativeShareAudio.js), once there is one.
  let sound = null
  let engineOpen = capture != null
  let preview = null
  // The canvas the preview stream is captured from, what draws the sidecar's pictures on it,
  // and this share's entry in previewTally.
  let previewCanvas = null
  let painter = null
  let tally = null
  // Turns "the self tile is seen" into requests, at most one change in 250 ms.
  let previewGate = null
  // The stream preview's decoder while the preview is the share itself, and
  // whether the choice between it and the JPEGs is made (nothing is asked for before).
  let streamDecoder = null
  let previewChosen = false
  // The placeholder track itself. The preview stream may carry a capture track by the time
  // this closes (a fallback), which is not ours to stop.
  let placeholderTrack = null
  // Events that came before the open said which process is ours.
  let early = []
  let waitConnected = null
  let openedRtp = null
  // Why the engine failed while starting, if it did.
  let startFailure = null
  // A codec change under way (changeCodec), and an encoder failure that came before the share
  // was live, told once it is.
  let changing = false
  let earlyEncoderFailure = null

  const closeEngine = () => {
    if (!engineOpen) return
    engineOpen = false
    engine.close(pid).catch(() => {})
  }
  const stopTimers = () => {
    clearTimeout(disconnectedTimer)
    clearTimeout(statsTimer)
    clearInterval(rateTimer)
    rateTimer = null
  }
  const stopPreview = () => {
    previewGate?.close()
    streamDecoder?.close()
    streamDecoder = null
  }

  const failure = (reason) => {
    if (closed || failed) return
    note('failed', { reason })
    if (!live) {
      startFailure ??= reason
      waitConnected?.reject(failedBeforeLive(reason))
      return
    }
    failed = true
    stopPreview()
    if (tally) tally.failedAt = Date.now()
    stopTimers()
    // The capture ended by itself: the share ends, Chromium would only ask again.
    if (reason === CAPTURE_ENDED) {
      console.log('[Soup] Native screen share: the capture ended')
      closeEngine()
      onEnded?.('capture-ended')
      return
    }
    console.warn(`[Soup] Native screen share failed: ${reason}`)
    // The source stays until its replacement takes over from it.
    closeEngine()
    onFailed?.(reason)
  }

  const watchStats = () => {
    clearTimeout(statsTimer)
    statsTimer = setTimeout(() => {
      statsTimer = null
      failure('engine-stalled')
    }, STATS_STALL_MS)
  }
  // A new interval from the latest stats, if any, for the codec sent now.
  const startRateLog = () => {
    rateLog = createShareRateLog({ path: 'native', codec: nativeCodecLabel(codec) })
    if (lastStats) rateLog.offer(nativeRateSample(lastStats, sentSize))
  }

  const onEvent = (event) => {
    if (closed) return
    if (pid == null) {
      early.push(event)
      return
    }
    if (event.pid !== pid) return
    if (event.type === 'stats') {
      lastStats = event
      if (connected && !failed) watchStats()
      // The interval starts at the first stats once live, when there were none at that moment.
      // Each later second goes into the line's frame gap.
      if (rateLog && !failed) {
        const sample = nativeRateSample(event, sentSize)
        if (rateLog.started) rateLog.observe(sample)
        else rateLog.offer(sample)
      }
      return
    }
    // The sharer's screen: drawn on the canvas only, never logged or kept in the history.
    if (event.type === 'preview') {
      painter?.offer(event)
      return
    }
    if (event.type === 'preview_frame') {
      streamDecoder?.offer(event)
      return
    }
    note(
      event.type,
      event.type === 'ice_state'
        ? { state: event.state }
        : event.type === 'capture_changed'
          ? { width: event.width, height: event.height }
          : event.type === 'closed'
            ? { reason: event.reason }
            : event.type === 'encoder_failed'
              ? { codec: event.codec }
              : {}
    )
    switch (event.type) {
      case 'capture_changed':
        if (configured.screen && video) {
          sentSize = fittedSize(event.width, event.height, video.width, video.height)
        }
        break
      case 'connected':
        connected = true
        watchStats()
        waitConnected?.resolve()
        break
      case 'ice_state':
        if (event.state === 'disconnected') {
          if (live && disconnectedTimer == null) {
            disconnectedTimer = setTimeout(() => {
              disconnectedTimer = null
              failure('ice-disconnected')
            }, DISCONNECTED_FAIL_MS)
          }
        } else if (event.state === 'connected' || event.state === 'completed') {
          clearTimeout(disconnectedTimer)
          disconnectedTimer = null
        }
        break
      case 'error':
        if (event.fatal) failure('engine-error')
        else console.warn(`[Soup] Native engine: ${event.message}`)
        break
      // Not fatal: the sidecar keeps the capture and the transport and sends nothing until a
      // codec change. Before the share is live it waits for it.
      case 'encoder_failed': {
        if (failed) break
        console.warn(
          `[Soup] Native share: the ${event.codec} encoder did not open: ${event.message}`
        )
        const told = { codec: event.codec, message: event.message }
        if (live) onEncoderFailed?.(told)
        else earlyEncoderFailure = told
        break
      }
      // Not fatal: the sound stopped and its source goes, the video goes on.
      case 'audio_error':
        if (!failed) sound?.ended(event.message)
        break
      case 'closed':
        failure(`engine-closed-${event.reason}`)
        break
      case 'exit':
        engineOpen = false
        failure('engine-exited')
        break
    }
  }
  const unsubscribe = engine.onEvent(onEvent)

  // The newest { format, epoch, key } from the worker, and the one the sidecar has.
  let latestKey = null
  let engineKey = null
  const deliverKey = () => {
    if (pid == null || latestKey === engineKey) return
    engineKey = latestKey
    engine.setKey(pid, latestKey).catch(() => failure('key-not-delivered'))
  }
  const onKeyChange = (change) => {
    if (closed || failed) return
    if (change.type === 'engine-key-lost') {
      failure('key-withdrawn')
      return
    }
    note('key', { epoch: change.epoch })
    latestKey = { format: change.format, epoch: change.epoch, key: change.key }
    deliverKey()
  }

  // `ownSource`: our source leaves our own books here too. A live share's
  // callers do that themselves (stopShareContext), or the node already did
  // (a replacement).
  const undo = ({ ownSource = false } = {}) => {
    if (closed) return
    closed = true
    stopTimers()
    unsubscribe()
    stopPreview()
    if (keyEngine != null) e2eeReleaseEngineKey(keyEngine)
    keyEngine = null
    closeEngine()
    // Before the transport's close takes it down on the node, so its Closed is no surprise.
    if (ownSource && sourceId != null) auxHandle?.closeSource(sourceId)
    sound?.close({ ownSource })
    auxHandle?.close().catch((err) => {
      console.log('[Soup] Closing the native share transport:', err?.message ?? err)
    })
    auxHandle = null
    if (tally) tally.endedAt = Date.now()
    placeholderTrack?.stop()
    // No copy of the key outlives the share.
    latestKey = null
    engineKey = null
  }

  // The sharer's own picture (soup/nativePreview.js): once live, and while the sharer's own
  // screen tile is seen, the sidecar is asked for preview pictures (fps 0 stops them while it
  // is not), drawn on the preview stream's canvas while the share is ours and the placeholder
  // track is still that stream's (a fallback swaps in Chromium's capture track). A sidecar
  // without pictures answers with a non-fatal error, and the grey card stays.
  const previewDrawable = () =>
    !closed &&
    !failed &&
    placeholderTrack?.readyState === 'live' &&
    preview?.getVideoTracks().includes(placeholderTrack) === true
  const drawPreview = (image, width, height) => {
    drawOnCanvas(previewCanvas, image, width, height)
    tally.canvas = { width: previewCanvas.width, height: previewCanvas.height }
    tally.lastDrawnAt = Date.now()
  }
  // A JPEG request has no mode in it; the stream's says so.
  const requestPreview = (fps) => {
    if (closed || failed || !engineOpen || pid == null || !engine.preview) return
    const mode = streamDecoder ? 'stream' : 'jpeg'
    tally?.requests.push({ fps, mode, t: Date.now() })
    note('preview-request', { fps, mode })
    const request = previewRequest(fps, previewOverride)
    if (streamDecoder) request.mode = 'stream'
    engine.preview(pid, request).catch(() => {})
  }
  // While the self tile is seen, a new stream request: the sidecar starts again at a key frame.
  const askPreviewKeyFrame = () => {
    if (previewGate?.sent) requestPreview(previewFps(previewOverride))
  }
  // The stream preview failed: JPEG pictures for the rest of this share. One that could not
  // keep up also marked the run, so later shares start with the JPEGs.
  const streamPreviewFailed = (reason) => {
    console.warn(
      `[Soup] Native share preview: the stream preview failed (${reason}), JPEG pictures from now on`
    )
    streamDecoder?.close()
    streamDecoder = null
    if (tally) {
      tally.mode = 'jpeg'
      tally.fallback = reason
    }
    // An unseen tile held for the stream preview: the JPEGs stop at once.
    previewGate?.endHold()
    if (previewGate?.sent) requestPreview(previewFps(previewOverride))
  }
  // The share itself where this machine's WebCodecs decodes its codec, else the JPEGs.
  const choosePreview = (choice) => {
    if (closed || failed) return
    if (choice.mode === 'stream') {
      // Drawn on the animation frames of the window that owns the canvas.
      const canvasWindow = previewCanvas?.ownerDocument?.defaultView ?? globalThis
      try {
        streamDecoder = createStreamPreviewDecoder({
          VideoDecoder: globalThis.VideoDecoder,
          EncodedVideoChunk: globalThis.EncodedVideoChunk,
          hardwareAcceleration: choice.hardwareAcceleration,
          draw: (frame) => drawPreview(frame, frame.displayWidth, frame.displayHeight),
          canDraw: previewDrawable,
          askKeyFrame: askPreviewKeyFrame,
          onFallback: streamPreviewFailed,
          requestFrame: (fn) => canvasWindow.requestAnimationFrame(fn),
          cancelFrame: (id) => canvasWindow.cancelAnimationFrame(id)
        })
        tally.stream = streamDecoder.counts
      } catch (err) {
        streamDecoder = null
        choice = { mode: 'jpeg', reason: `no decoder: ${err?.message ?? err}` }
      }
    }
    tally.mode = choice.mode
    tally.acceleration = choice.hardwareAcceleration ?? null
    if (choice.mode === 'jpeg') {
      console.log(`[Soup] Native share preview: JPEG pictures (${choice.reason})`)
    } else {
      console.log(
        `[Soup] Native share preview: the share itself (WebCodecs, ${choice.hardwareAcceleration})`
      )
    }
    previewChosen = true
    previewGate.set(previewSeen() === true)
  }
  const startPreview = () => {
    tally = {
      pid,
      startedAt: Date.now(),
      failedAt: null,
      endedAt: null,
      lastDrawnAt: null,
      requests: [],
      counts: null,
      // 'stream' or 'jpeg' once chosen, why a stream preview fell back, its decoder's counts.
      mode: null,
      acceleration: null,
      fallback: null,
      stream: null,
      canvas: { width: previewCanvas.width, height: previewCanvas.height }
    }
    painter = createPreviewPainter({
      decode: decodePreviewPicture,
      draw: (image) => drawPreview(image, image.width, image.height),
      release: (image) => image?.close?.(),
      canDraw: previewDrawable
    })
    tally.counts = painter.counts
    previewTally.push(tally)
    if (previewTally.length > PREVIEW_TALLY_LIMIT) previewTally.shift()
    // While no pictures come the canvas keeps the last one.
    // A stream preview goes on for STREAM_PREVIEW_HOLD_MS after the tile stops being seen, so
    // coming back within that sends nothing and costs the viewers no key frame.
    previewGate = createPreviewGate({
      send: (seen) => requestPreview(seen ? previewFps(previewOverride) : 0),
      holdMs: () => (streamDecoder ? STREAM_PREVIEW_HOLD_MS : 0)
    })
    // Nothing is asked for before the choice; the gate then takes the tile as it is.
    // The shape the share sends: a software decoder gets the stream only up to 1080p60.
    chooseStreamPreview(globalThis.VideoDecoder, codec, shape)
      .then(choosePreview)
      .catch((err) => {
        console.warn('[Soup] Native share preview did not start:', err?.message ?? err)
      })
  }

  const step = (name) => {
    if (!isActive()) throw superseded()
    if (startFailure) throw failedBeforeLive(startFailure)
    note(name)
  }

  try {
    step('create-transport')
    const handle = await aux.create()
    auxHandle = handle
    sound = createNativeShareAudio({
      request: audio,
      aux: handle,
      streamKey,
      stats: () => lastStats,
      onEnded: (message) => {
        note('audio-ended')
        onAudioError?.(message)
      }
    })
    step('transport')
    const transport = handle.parameters
    if (!transport) throw new Error('The voice node sent no transport parameters')

    const { engine: engineId, kid, counter, ...firstKey } = await e2eeEngineKey(onKeyChange)
    keyEngine = engineId
    latestKey ??= { format: firstKey.format, epoch: firstKey.epoch, key: firstKey.key }
    step('key')

    // Chromium's ceiling for the same share, held under the setting's limit.
    const ceilingBps = screenEncodingFor({
      width: shape.width,
      height: shape.height,
      fps: shape.fps,
      codec: { mimeType: nativeCodecMime(codec) },
      optimizeFor
    }).maxBitrate
    const { maxBitrate, startBitrate } = nativeShareBitrates({
      ceilingBps,
      limitMbps: maxBitrateMbps
    })
    note('open', { epoch: latestKey.epoch, codec })
    engineOpen = true
    engineKey = latestKey
    let opened
    try {
      opened = await engine.open({
        router_rtp_capabilities: aux.routerCapabilities(),
        transport,
        e2ee: {
          format: engineKey.format,
          epoch: engineKey.epoch,
          key: engineKey.key,
          kid,
          counter,
          source: { tag: STREAM_SOURCE_TAG, stream_key: streamKey }
        },
        source,
        // Starts no higher than Chromium's path for the same ceiling, nor 5 Mbps, nor the
        // maximum (lib/nativeShareBitrate.js).
        // A share for motion gives way on size before frame rate on a tight link.
        video: {
          start_bitrate: startBitrate,
          max_bitrate: maxBitrate,
          ...(openList ? { codecs: openList } : { codec }),
          degrade: optimizeFor === 'motion' ? 'size' : 'rate'
        },
        ...(audio ? { audio } : {})
      })
    } catch (err) {
      engineOpen = false
      throw err
    }
    pid = opened.pid
    openedRtp = opened.rtp_parameters
    // With the list, main opened with the first the sidecar has.
    if (typeof opened.codec === 'string') codec = opened.codec
    sound.opened(opened)
    note('opened', { pid, kid, codec, audio: sound.onSidecar })
    for (const event of early.splice(0)) onEvent(event)
    early = null
    // A key that changed while the open was on its way.
    deliverKey()
    if (!isActive()) throw superseded()

    // A message the node cannot parse would end the whole voice session.
    const dtlsParameters = engineDtlsParameters(opened.dtls_parameters)
    step('connect-transport')
    await handle.connect(dtlsParameters)
    step('create-source')
    sourceId = await handle.createSource(opened.rtp_parameters, streamKey)
    // The sound's source is on the node before the engine sends any.
    if (sound.onSidecar) {
      step('create-audio-source')
      const audioSourceId = await sound.createSource(isActive)
      if (audioSourceId != null) note('audio-source', { sourceId: audioSourceId })
    }
    step('start')
    if ((await engine.start(pid)) !== true) throw new Error('media engine is gone')

    if (!connected) {
      await new Promise((resolve, reject) => {
        if (startFailure) {
          reject(failedBeforeLive(startFailure))
          return
        }
        const timer = setTimeout(
          () => reject(new Error('media engine did not connect in time')),
          CONNECT_TIMEOUT_MS
        )
        waitConnected = {
          resolve: () => {
            clearTimeout(timer)
            resolve()
          },
          reject: (err) => {
            clearTimeout(timer)
            reject(err)
          }
        }
      })
      waitConnected = null
    }
    step('live')
    live = true
    sound.goLive()
    const placeholder = placeholderStream()
    preview = placeholder.stream
    previewCanvas = placeholder.canvas
    placeholderTrack = preview.getVideoTracks()[0] ?? null
    console.log(
      `[Soup] Native screen share live: source ${sourceId}, engine pid ${pid}, ${codec}` +
        (sound.producer ? `, sound source ${sound.producer.id}` : '')
    )
    startRateLog()
    rateTimer = setInterval(() => {
      if (closed || failed || !lastStats) return
      rateLog.offer(nativeRateSample(lastStats, sentSize))
    }, SHARE_RATE_INTERVAL_MS)
    // The preview never costs the share.
    try {
      startPreview()
    } catch (err) {
      console.warn('[Soup] Native share preview did not start:', err?.message ?? err)
    }
    // Told on a later turn, once the caller holds the share this resolves with.
    if (earlyEncoderFailure) {
      const told = earlyEncoderFailure
      earlyEncoderFailure = null
      setTimeout(() => {
        if (!closed && !failed) onEncoderFailed?.(told)
      }, 0)
    }
  } catch (err) {
    undo({ ownSource: true })
    if (startFailure === CAPTURE_ENDED || /capture_ended/.test(err?.message ?? '')) {
      throw new NativeCaptureEndedError()
    }
    throw err
  }

  // The sidecar's set_codec: a new stream in `next` (the sidecar's name) on the same capture and
  // transport, whose source replaces this share's on the node (viewers keep the tile and move to
  // it), then `start` for it. One at a time. Resolves with { previousId, id, codec }; rejects
  // when the sidecar refused it, the node did not take the source, or the share ended
  // meanwhile (then it is left alone).
  const changeCodec = async (next) => {
    if (closed || failed || !live || pid == null) throw new Error('The native share is not live')
    if (changing) throw new Error('A codec change of the native share is under way')
    changing = true
    const gone = () => closed || failed
    try {
      note('set-codec', { codec: next })
      const answer = await engine.setCodec(pid, next)
      if (gone()) throw new Error('The native share ended during its codec change')
      const previousId = sourceId
      const nextId = await auxHandle.createSource(answer.rtp_parameters, streamKey, previousId)
      if (gone()) {
        auxHandle?.closeSource(nextId)
        throw new Error('The native share ended during its codec change')
      }
      sourceId = nextId
      openedRtp = answer.rtp_parameters
      codec = answer.codec ?? next
      note('codec-set', { codec, sourceId })
      if ((await engine.start(pid)) !== true) throw new Error('media engine is gone')
      // The frame rate line names the codec it measures.
      startRateLog()
      console.log(`[Soup] Native screen share now ${codec}: source ${sourceId} (was ${previousId})`)
      return { previousId, id: sourceId, codec }
    } finally {
      changing = false
    }
  }

  return {
    native: true,
    // Each codec change replaces the source, so these follow it.
    get id() {
      return sourceId
    },
    get rtpParameters() {
      return openedRtp
    },
    // The sidecar's name of the codec sent now.
    get codec() {
      return codec
    },
    // The share's sound from the sidecar: its producer-like object while it is sent, else null;
    // why there is none, to be told once (null when there is nothing to tell); and whether the
    // sidecar took the share's sound at all, so that a move to Chromium takes it over.
    get audioProducer() {
      return sound?.producer ?? null
    },
    get audioError() {
      return sound?.error ?? null
    },
    get audioOnSidecar() {
      return sound?.onSidecar === true
    },
    kind: 'video',
    appData: { produced: 'ScreenShare', streamKey },
    rtpSender: null,
    preview,
    changeCodec,
    get closed() {
      return closed
    },
    get paused() {
      return paused
    },
    // The node pauses the source (setSharePaused). The engine keeps sending.
    pause() {
      paused = true
    },
    resume() {
      paused = false
    },
    // Whether the sharer's own screen tile is seen: pictures only while it is. `stopAsked`: it is
    // not seen because the person stopped the preview, which is not held.
    setPreviewSeen(seen, { stopAsked = false } = {}) {
      if (!closed && !failed && previewChosen) {
        previewGate?.set(seen === true, { now: seen !== true && stopAsked === true })
      }
    },
    close() {
      if (closed) return
      note('close')
      undo()
    },
    getStats: async () => new Map(),
    // The engine's latest once-a-second statistics, for the stream debug overlay and the
    // connection panel (soup/streamDiagnostics.js). Null until the first arrives.
    get debugStats() {
      return lastStats
    },
    replaceTrack: async () => {
      throw new Error('A native screen share has no track to replace')
    },
    // For the test hooks (PYLON_TEST=1). No key material.
    testInfo: () => ({
      native: true,
      sourceId,
      codec,
      pid,
      live,
      failed,
      closed,
      stats: lastStats,
      audio: sound ? sound.testInfo() : null,
      events: history.map((entry) => ({ ...entry })),
      preview: tally
        ? {
            mode: tally.mode,
            fallback: tally.fallback,
            counts: { ...tally.counts },
            stream: tally.stream ? { ...tally.stream } : null,
            canvas: { ...tally.canvas }
          }
        : null
    })
  }
}
